//! Workspace-verified clickable file-path detection and linkification for
//! assistant Markdown prose, inline code, and tables.
//!
//! Uses a bounded TTL existence cache so streaming renders never spam
//! filesystem `stat()` calls and non-existent tokens (such as `v1.2/foo` or
//! `application/json`) are never falsely styled as clickable links.

use ratatui::prelude::*;
use rayucode_tui_messages::PreparedFileLink;
use rayucode_tui_style::theme::file_link_color;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Per-session UI state for inline expandable tool outputs (Bash & structured
/// diffs) and target `:line` highlights in the Right Side Panel code viewer.
#[derive(Clone, Debug, Default)]
pub struct RichDisplayUiState {
    pub(crate) expanded_tool_ids: HashSet<String>,
    pub(crate) expanded_tool_outputs_version: u64,
    pub(crate) side_panel_highlight_lines: HashMap<String, usize>,
}

impl RichDisplayUiState {
    pub fn clear(&mut self) {
        self.expanded_tool_ids.clear();
        self.expanded_tool_outputs_version = self.expanded_tool_outputs_version.wrapping_add(1);
        self.side_panel_highlight_lines.clear();
    }

    pub fn toggle_tool(&mut self, tool_key: &str) {
        if !self.expanded_tool_ids.remove(tool_key) {
            self.expanded_tool_ids.insert(tool_key.to_string());
        }
        self.expanded_tool_outputs_version = self.expanded_tool_outputs_version.wrapping_add(1);
    }

    pub fn is_tool_expanded(&self, tool_key: &str) -> bool {
        self.expanded_tool_ids.contains(tool_key)
    }

    pub fn highlight_line(&self, page_id: &str) -> Option<usize> {
        self.side_panel_highlight_lines.get(page_id).copied()
    }

    pub fn set_highlight_line(&mut self, page_id: String, line: Option<usize>) {
        if let Some(line) = line {
            self.side_panel_highlight_lines.insert(page_id, line);
        } else {
            self.side_panel_highlight_lines.remove(&page_id);
        }
    }
}

const PATH_CACHE_MAX_ENTRIES: usize = 2048;
const PATH_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_CANDIDATE_BYTES: usize = 300;

/// Exact color used by `rayucode-tui-markdown` for explicit `[label](url)` links.
/// Never restyle those spans so `markdown_link_target` stays 100% intact.
const MARKDOWN_LINK_FG: Color = Color::Rgb(120, 180, 240);

#[derive(Default)]
struct PathExistsCache {
    entries: HashMap<(PathBuf, String), (bool, Instant)>,
}

static PATH_EXISTS_CACHE: OnceLock<Mutex<PathExistsCache>> = OnceLock::new();

fn path_cache() -> &'static Mutex<PathExistsCache> {
    PATH_EXISTS_CACHE.get_or_init(|| Mutex::new(PathExistsCache::default()))
}

#[cfg(test)]
pub(crate) fn clear_path_exists_cache() {
    if let Ok(mut cache) = path_cache().lock() {
        cache.entries.clear();
    }
}

/// Split a path token into `(path_without_line, Option<1_based_line>)`.
///
/// Supports:
/// - `path/to/file.rs:42`
/// - `path/to/file.rs:42:10`
/// - `path/to/file.rs:42-55` / `path/to/file.rs:42–55`
/// - `path/to/file.rs#L42`
/// - `path/to/file.rs#L42-L55`
pub(crate) fn parse_file_path_with_line(token: &str) -> (&str, Option<usize>) {
    if token.is_empty() || token.contains("://") {
        return (token, None);
    }

    // Handle `#L42` or `#L42-L55` / `#L42-55`
    if let Some((base, frag)) = token.rsplit_once('#')
        && !base.is_empty()
        && let Some(rest) = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))
    {
        let digits: &str = rest.split(['-', '–']).next().unwrap_or("");
        if !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(line) = digits.parse::<usize>()
            && line >= 1
        {
            return (base, Some(line));
        }
    }

    // Handle `:line:col`, `:line-end` / `:line–end`, or `:line`
    if let Some((before_last, last)) = token.rsplit_once(':')
        && !before_last.is_empty()
        && !last.is_empty()
    {
        if last.bytes().all(|b| b.is_ascii_digit())
            && let Ok(last_num) = last.parse::<usize>()
        {
            if let Some((base, mid)) = before_last.rsplit_once(':')
                && !base.is_empty()
                && !mid.is_empty()
                && mid.bytes().all(|b| b.is_ascii_digit())
                && let Ok(line) = mid.parse::<usize>()
                && line >= 1
            {
                return (base, Some(line));
            }
            if last_num >= 1 {
                return (before_last, Some(last_num));
            }
        } else if let Some((start_s, end_s)) = last.split_once('-').or_else(|| last.split_once('–'))
            && !start_s.is_empty()
            && !end_s.is_empty()
            && start_s.bytes().all(|b| b.is_ascii_digit())
            && end_s.bytes().all(|b| b.is_ascii_digit())
            && let Ok(start_line) = start_s.parse::<usize>()
            && start_line >= 1
        {
            return (before_last, Some(start_line));
        }
    }

    (token, None)
}

fn has_known_file_name_or_ext(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    if matches!(
        base,
        "Cargo.toml"
            | "Cargo.lock"
            | "Makefile"
            | "Dockerfile"
            | "Justfile"
            | "README"
            | "README.md"
            | "LICENSE"
            | "AGENTS.md"
            | "CLAUDE.md"
            | "package.json"
            | "tsconfig.json"
    ) {
        return true;
    }
    let Some((_, ext)) = base.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "mts"
            | "cts"
            | "py"
            | "go"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "java"
            | "kt"
            | "kts"
            | "swift"
            | "zig"
            | "rb"
            | "php"
            | "lua"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "md"
            | "mdx"
            | "toml"
            | "json"
            | "jsonc"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "sql"
            | "txt"
            | "env"
            | "ini"
            | "cfg"
            | "conf"
            | "lock"
            | "proto"
            | "graphql"
            | "gql"
            | "svelte"
            | "vue"
            | "astro"
    )
}

/// Fast lexical pre-filter before touching the workspace stat cache.
pub(crate) fn looks_like_file_path_candidate(path: &str) -> bool {
    if path.is_empty()
        || path.len() > MAX_CANDIDATE_BYTES
        || path.contains("://")
        || path.starts_with('-')
        || path.starts_with("mailto:")
        || path.starts_with("http:")
        || path.starts_with("https:")
        || path.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    // Reject bare slashes or dots (`.`, `..`, `/`)
    if path.bytes().all(|b| b == b'/' || b == b'.') {
        return false;
    }
    if path.contains('/') {
        let last = path.rsplit('/').next().unwrap_or("");
        return !last.is_empty() && last != "." && last != "..";
    }
    has_known_file_name_or_ext(path)
}

/// Resolve a candidate path relative to `working_dir` and check whether it refers
/// to an existing regular file on disk, backed by a bounded 5-second TTL cache.
pub(crate) fn workspace_file_exists(working_dir: &Path, candidate: &str) -> bool {
    if !looks_like_file_path_candidate(candidate) {
        return false;
    }
    let key = (working_dir.to_path_buf(), candidate.to_string());
    let now = Instant::now();

    if let Ok(cache) = path_cache().lock()
        && let Some(&(exists, stamp)) = cache.entries.get(&key)
        && now.saturating_duration_since(stamp) < PATH_CACHE_TTL
    {
        return exists;
    }

    let path = Path::new(candidate);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    let exists = std::fs::metadata(&resolved)
        .map(|meta| meta.is_file())
        .unwrap_or(false);

    if let Ok(mut cache) = path_cache().lock() {
        if cache.entries.len() >= PATH_CACHE_MAX_ENTRIES {
            cache.entries.clear();
        }
        cache.entries.insert(key, (exists, now));
    }

    exists
}

/// Strip outer wrappers (`(...)`, `[...]`, `<...>`, quotes) and trailing
/// prose punctuation from a whitespace-delimited token, returning the inner
/// slice bounds relative to `token`.
fn trim_token_wrappers(token: &str) -> Option<(usize, usize)> {
    let mut start = 0usize;
    let mut end = token.len();

    while start < end {
        let first = token[start..end].chars().next()?;
        if matches!(first, '(' | '[' | '<' | '{' | '"' | '\'' | '`') {
            start += first.len_utf8();
        } else {
            break;
        }
    }

    while end > start {
        let last = token[start..end].chars().next_back()?;
        if matches!(
            last,
            ')' | ']' | '>' | '}' | '"' | '\'' | '`' | ',' | ';' | '!' | '?' | '.' | ':'
        ) {
            // Preserve `file.rs:` only if we didn't accidentally cut off a valid `:line`
            // (trailing `:` with no digits after it IS prose punctuation like `see src/a.rs:`).
            end -= last.len_utf8();
        } else {
            break;
        }
    }

    (end > start).then_some((start, end))
}

/// Scan rendered assistant Markdown lines, style workspace-verified file paths
/// with `file_link_color()` + underline, and return exact click hit regions.
///
/// Fenced code block bodies (`┌─ ...` through `└─`) and existing explicit
/// Markdown links (`link_fg() + UNDERLINED`) are left untouched.
pub(crate) fn linkify_rendered_lines(
    lines: &mut [Line<'static>],
    working_dir: &Path,
) -> Vec<PreparedFileLink> {
    let mut links = Vec::new();
    let mut in_code_frame = false;
    let link_color = file_link_color();

    for (line_idx, line) in lines.iter_mut().enumerate() {
        let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let trimmed = plain.trim_start();
        let frame_trimmed = trimmed.trim_start_matches(['│', '┃', ' ']);
        if frame_trimmed.starts_with("┌─") {
            in_code_frame = true;
            continue;
        }
        if in_code_frame {
            if frame_trimmed.starts_with("└─") {
                in_code_frame = false;
            }
            continue;
        }

        let mut col = 0usize;
        let mut modified = false;
        let mut new_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len());

        for span in &line.spans {
            let text = span.content.as_ref();
            let span_width = UnicodeWidthStr::width(text);

            // Preserve explicit Markdown links untouched so `markdown_link_target`
            // never loses sync.
            let is_md_link = span.style.fg == Some(MARKDOWN_LINK_FG)
                && span.style.add_modifier.contains(Modifier::UNDERLINED);
            if is_md_link || text.trim().is_empty() {
                new_spans.push(span.clone());
                col += span_width;
                continue;
            }

            // Collect verified matches inside this span: `(byte_start, byte_end, path, line_num)`.
            let mut matches: Vec<(usize, usize, String, Option<usize>)> = Vec::new();
            let mut pos = 0usize;
            while pos < text.len() {
                // Skip whitespace
                if let Some(ch) = text[pos..].chars().next()
                    && ch.is_whitespace()
                {
                    pos += ch.len_utf8();
                    continue;
                }
                let tok_start = pos;
                while let Some(ch) = text[pos..].chars().next() {
                    if ch.is_whitespace() {
                        break;
                    }
                    pos += ch.len_utf8();
                }
                let tok_end = pos;
                let token = &text[tok_start..tok_end];
                if let Some((inner_s, inner_e)) = trim_token_wrappers(token) {
                    let candidate_full = &token[inner_s..inner_e];
                    let (path_only, line_num) = parse_file_path_with_line(candidate_full);
                    if workspace_file_exists(working_dir, path_only) {
                        matches.push((
                            tok_start + inner_s,
                            tok_start + inner_e,
                            path_only.to_string(),
                            line_num,
                        ));
                    }
                }
            }

            if matches.is_empty() {
                new_spans.push(span.clone());
                col += span_width;
                continue;
            }

            modified = true;
            let mut cursor = 0usize;
            let mut cur_col = col;
            for (m_start, m_end, path, line_num) in matches {
                if m_start > cursor {
                    let prefix = &text[cursor..m_start];
                    cur_col += UnicodeWidthStr::width(prefix);
                    new_spans.push(Span::styled(prefix.to_string(), span.style));
                }
                let matched = &text[m_start..m_end];
                let match_w = UnicodeWidthStr::width(matched);
                let link_style = span.style.fg(link_color).add_modifier(Modifier::UNDERLINED);
                new_spans.push(Span::styled(matched.to_string(), link_style));
                links.push(PreparedFileLink {
                    abs_line: line_idx,
                    col_start: cur_col,
                    col_width: match_w,
                    path,
                    line_number: line_num,
                });
                cur_col += match_w;
                cursor = m_end;
            }
            if cursor < text.len() {
                new_spans.push(Span::styled(text[cursor..].to_string(), span.style));
            }
            col += span_width;
        }

        if modified {
            line.spans = new_spans;
        }
    }

    links
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parse_file_path_with_line_supports_colon_col_and_hash_l() {
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42"),
            ("src/lib.rs", Some(42))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42:10"),
            ("src/lib.rs", Some(42))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42-58"),
            ("src/lib.rs", Some(42))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42–58"),
            ("src/lib.rs", Some(42))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs#L17"),
            ("src/lib.rs", Some(17))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs#L17-L29"),
            ("src/lib.rs", Some(17))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs"),
            ("src/lib.rs", None)
        );
        assert_eq!(
            parse_file_path_with_line("https://example.com:443/a"),
            ("https://example.com:443/a", None)
        );
    }

    #[test]
    fn linkify_styles_only_existing_workspace_files_and_skips_code_blocks() {
        clear_path_exists_cache();
        let tmp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/foo.rs"), "fn main() {}\n").unwrap();

        let mut lines = vec![
            Line::from(vec![
                Span::raw("Updated "),
                Span::styled("src/foo.rs:42", Style::default().bg(Color::Rgb(45, 45, 45))),
                Span::raw(" and ignored v1.2/bar.rs and application/json."),
            ]),
            Line::from("┌─ rust "),
            Line::from("│ // see src/foo.rs:10 inside code block"),
            Line::from("└─"),
            Line::from("│ ┌─ rust "),
            Line::from("│ │ // see src/foo.rs:11 inside blockquoted code block"),
            Line::from("│ └─"),
            Line::from("See (src/foo.rs#L5) and src/foo.rs:12-20 │ notes."),
        ];

        let links = linkify_rendered_lines(&mut lines, tmp.path());
        assert_eq!(links.len(), 3, "links={links:?}");
        assert_eq!(links[0].abs_line, 0);
        assert_eq!(links[0].col_start, 8);
        assert_eq!(links[0].col_width, "src/foo.rs:42".len());
        assert_eq!(links[0].path, "src/foo.rs");
        assert_eq!(links[0].line_number, Some(42));
        // Inline-code background should be preserved while fg becomes file_link_color + underlined.
        assert_eq!(lines[0].spans[1].style.fg, Some(file_link_color()));
        assert!(
            lines[0].spans[1]
                .style
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        assert_eq!(lines[0].spans[1].style.bg, Some(Color::Rgb(45, 45, 45)));

        // Both normal and blockquoted code block lines were skipped.
        assert_eq!(lines[2].spans.len(), 1);
        assert_eq!(lines[2].spans[0].style.fg, None);
        assert_eq!(lines[5].spans.len(), 1);
        assert_eq!(lines[5].spans[0].style.fg, None);

        // Prose line after code blocks linkified both `#L5` and `:12-20` ranges.
        assert_eq!(links[1].abs_line, 7);
        assert_eq!(links[1].path, "src/foo.rs");
        assert_eq!(links[1].line_number, Some(5));
        assert_eq!(links[1].col_start, 5); // "See ("
        assert_eq!(links[2].abs_line, 7);
        assert_eq!(links[2].path, "src/foo.rs");
        assert_eq!(links[2].line_number, Some(12));
    }
}
