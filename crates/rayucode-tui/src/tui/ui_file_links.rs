//! Workspace-verified clickable file-path detection, resolution, and
//! linkification for assistant Markdown prose, inline code, tables, and
//! wrapped lines.
//!
//! Uses a bounded TTL existence cache so streaming renders never spam
//! filesystem `stat()` calls and non-existent tokens (such as `v1.2/foo` or
//! `application/json`) are never falsely styled as clickable links.

use ratatui::prelude::*;
use rayucode_tui_messages::PreparedFileLink;
use rayucode_tui_style::theme::file_link_color;
use std::borrow::Cow;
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
const DIR_CACHE_MAX_ENTRIES: usize = 128;
const MAX_CHILD_DIR_PROBES: usize = 32;
const MAX_CANDIDATE_BYTES: usize = 320;

/// Exact color used by `rayucode-tui-markdown` for explicit `[label](url)` links.
/// Never restyle those spans so `markdown_link_target` stays 100% intact.
const MARKDOWN_LINK_FG: Color = Color::Rgb(120, 180, 240);

#[derive(Default)]
struct PathExistsCache {
    stat_entries: HashMap<PathBuf, (bool, Instant)>,
    git_roots: HashMap<PathBuf, (Option<PathBuf>, Instant)>,
    child_dirs: HashMap<PathBuf, (Vec<PathBuf>, Instant)>,
}

static PATH_EXISTS_CACHE: OnceLock<Mutex<PathExistsCache>> = OnceLock::new();

fn path_cache() -> &'static Mutex<PathExistsCache> {
    PATH_EXISTS_CACHE.get_or_init(|| Mutex::new(PathExistsCache::default()))
}

#[cfg(test)]
pub(crate) fn clear_path_exists_cache() {
    if let Ok(mut cache) = path_cache().lock() {
        cache.stat_entries.clear();
        cache.git_roots.clear();
        cache.child_dirs.clear();
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode `%XX` sequences (used by `file://` URLs with spaces or
/// unicode characters). Leaves malformed escapes untouched.
pub(crate) fn decode_percent_utf8(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().contains(&b'%') {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(decoded) => Cow::Owned(decoded),
        Err(_) => Cow::Borrowed(input),
    }
}

/// Strip a leading `file://` scheme (case-insensitive) from `token`, returning
/// the remaining raw path slice (preserving any `#L…` or `:line` suffix).
fn strip_file_scheme(token: &str) -> Option<&str> {
    let prefix = token.get(..7)?;
    if !prefix.eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &token[7..];
    // On Windows, `file:///C:/path` carries a leading slash before the drive letter.
    let bytes = rest.as_bytes();
    if cfg!(windows)
        && bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return Some(&rest[1..]);
    }
    Some(rest)
}

/// Decode a `file://` URL (or raw path) into a filesystem path string.
pub(crate) fn normalize_file_url_path(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    if let Some(rest) = strip_file_scheme(trimmed) {
        decode_percent_utf8(rest)
    } else if trimmed.contains('%') {
        decode_percent_utf8(trimmed)
    } else {
        Cow::Borrowed(trimmed)
    }
}

fn parse_positive_usize(digits: &str) -> Option<usize> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match digits.parse::<usize>() {
        Ok(n) if n >= 1 => Some(n),
        _ => None,
    }
}

/// Split a path token into `(path_without_line, Option<1_based_line>)`.
///
/// Supports:
/// - `file:///abs/path/file.rs#L42` / `file:///abs/path/file.rs:42`
/// - `path/to/file.rs:42`
/// - `path/to/file.rs:42:10` / `path/to/file.rs:42:10-45:20`
/// - `path/to/file.rs:42-55` / `path/to/file.rs:42–55`
/// - `path/to/file.rs#L42` / `path/to/file.rs#L42-L55`
/// - `path/to/file.rs(42)` / `path/to/file.rs(42,10)`
pub(crate) fn parse_file_path_with_line(token: &str) -> (&str, Option<usize>) {
    if token.is_empty() {
        return (token, None);
    }
    let effective = if let Some(stripped) = strip_file_scheme(token) {
        stripped
    } else if token.contains("://") {
        return (token, None);
    } else {
        token
    };

    // Handle `#L42` or `#L42-L55` / `#L42-55`
    if let Some((base, frag)) = effective.rsplit_once('#')
        && !base.is_empty()
        && let Some(rest) = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))
    {
        let digits: &str = rest.split(['-', '–']).next().unwrap_or("");
        if let Some(line) = parse_positive_usize(digits) {
            return (base, Some(line));
        }
    }

    // Handle `path(42)` or `path(42,10)`
    if let Some(without_close) = effective.strip_suffix(')')
        && let Some((base, inner)) = without_close.rsplit_once('(')
        && !base.is_empty()
        && !inner.is_empty()
    {
        let first = inner.split([',', ':', '-', '–']).next().unwrap_or("");
        let rest_valid = inner
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b',' | b':' | b'-' | b' '));
        if rest_valid && let Some(line) = parse_positive_usize(first.trim()) {
            return (base, Some(line));
        }
    }

    // Handle `:line:col-end:col`, `:line:col`, `:line-end` / `:line–end`, or `:line`
    if let Some((before_last, last)) = effective.rsplit_once(':')
        && !before_last.is_empty()
        && !last.is_empty()
    {
        if let Some(last_num) = parse_positive_usize(last) {
            // Check `:line:col` or `:line:col-end:col` where `before_last` is `path:line:col-end`
            if let Some((base, mid)) = before_last.rsplit_once(':')
                && !base.is_empty()
            {
                if let Some(line) = parse_positive_usize(mid) {
                    return (base, Some(line));
                }
                if let Some((mid_first, mid_end)) =
                    mid.split_once('-').or_else(|| mid.split_once('–'))
                    && parse_positive_usize(mid_first).is_some()
                    && parse_positive_usize(mid_end).is_some()
                    && let Some((real_base, real_line_s)) = base.rsplit_once(':')
                    && !real_base.is_empty()
                    && let Some(line) = parse_positive_usize(real_line_s)
                {
                    return (real_base, Some(line));
                }
            }
            return (before_last, Some(last_num));
        } else if let Some((start_s, end_s)) = last.split_once('-').or_else(|| last.split_once('–'))
            && let Some(start_line) = parse_positive_usize(start_s)
            && parse_positive_usize(end_s).is_some()
        {
            return (before_last, Some(start_line));
        }
    }

    (effective, None)
}

fn has_known_file_name_or_ext(path: &str) -> bool {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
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
            | "GEMINI.md"
            | "DESIGN.md"
            | "CHANGELOG.md"
            | "package.json"
            | "tsconfig.json"
            | ".gitignore"
            | ".gitattributes"
            | ".dockerignore"
            | ".editorconfig"
            | ".env"
            | ".env.local"
            | ".env.example"
    ) {
        return true;
    }
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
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
            | "pyi"
            | "go"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hpp"
            | "cs"
            | "java"
            | "kt"
            | "kts"
            | "swift"
            | "dart"
            | "scala"
            | "zig"
            | "rb"
            | "php"
            | "lua"
            | "ex"
            | "exs"
            | "erl"
            | "ml"
            | "hs"
            | "r"
            | "jl"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "bat"
            | "cmd"
            | "md"
            | "mdx"
            | "markdown"
            | "rst"
            | "toml"
            | "json"
            | "jsonc"
            | "json5"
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
            | "log"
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
            | "prisma"
            | "tf"
            | "hcl"
            | "nix"
            | "sol"
            | "gradle"
            | "groovy"
            | "diff"
            | "patch"
            | "csv"
            | "tsv"
            | "svg"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "pdf"
    )
}

/// Fast lexical pre-filter before touching the workspace stat cache.
pub(crate) fn looks_like_file_path_candidate(path: &str) -> bool {
    let normalized = strip_file_scheme(path).unwrap_or(path);
    if normalized.is_empty()
        || normalized.len() > MAX_CANDIDATE_BYTES
        || normalized.contains("://")
        || normalized.starts_with('-')
        || normalized.starts_with("mailto:")
        || normalized.starts_with("http:")
        || normalized.starts_with("https:")
        || normalized
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    // Reject bare slashes or dots (`.`, `..`, `/`)
    if normalized.bytes().all(|b| b == b'/' || b == b'.') {
        return false;
    }
    if normalized.contains('/') {
        let last = normalized.rsplit('/').next().unwrap_or("");
        return !last.is_empty() && last != "." && last != "..";
    }
    has_known_file_name_or_ext(normalized)
}

fn stat_is_file_cached(resolved: &Path) -> bool {
    let now = Instant::now();
    if let Ok(cache) = path_cache().lock()
        && let Some(&(exists, stamp)) = cache.stat_entries.get(resolved)
        && now.saturating_duration_since(stamp) < PATH_CACHE_TTL
    {
        return exists;
    }

    let exists = std::fs::metadata(resolved)
        .map(|meta| meta.is_file())
        .unwrap_or(false);

    if let Ok(mut cache) = path_cache().lock() {
        if cache.stat_entries.len() >= PATH_CACHE_MAX_ENTRIES {
            cache.stat_entries.clear();
        }
        cache
            .stat_entries
            .insert(resolved.to_path_buf(), (exists, now));
    }
    exists
}

fn find_git_root_cached(working_dir: &Path) -> Option<PathBuf> {
    let now = Instant::now();
    if let Ok(cache) = path_cache().lock()
        && let Some((root, stamp)) = cache.git_roots.get(working_dir)
        && now.saturating_duration_since(*stamp) < PATH_CACHE_TTL
    {
        return root.clone();
    }

    let mut found = None;
    let mut cur = Some(working_dir);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            found = Some(dir.to_path_buf());
            break;
        }
        cur = dir.parent();
    }

    if let Ok(mut cache) = path_cache().lock() {
        if cache.git_roots.len() >= DIR_CACHE_MAX_ENTRIES {
            cache.git_roots.clear();
        }
        cache
            .git_roots
            .insert(working_dir.to_path_buf(), (found.clone(), now));
    }
    found
}

fn immediate_child_dirs_cached(working_dir: &Path) -> Vec<PathBuf> {
    let now = Instant::now();
    if let Ok(cache) = path_cache().lock()
        && let Some((dirs, stamp)) = cache.child_dirs.get(working_dir)
        && now.saturating_duration_since(*stamp) < PATH_CACHE_TTL
    {
        return dirs.clone();
    }

    let mut dirs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(working_dir) {
        for entry in entries.flatten() {
            if dirs.len() >= MAX_CHILD_DIR_PROBES {
                break;
            }
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            }
        }
    }

    if let Ok(mut cache) = path_cache().lock() {
        if cache.child_dirs.len() >= DIR_CACHE_MAX_ENTRIES {
            cache.child_dirs.clear();
        }
        cache
            .child_dirs
            .insert(working_dir.to_path_buf(), (dirs.clone(), now));
    }
    dirs
}

fn expand_tilde_path(candidate: &str) -> Option<PathBuf> {
    let rest = candidate.strip_prefix("~/")?;
    let home = dirs::home_dir()?;
    Some(home.join(rest))
}

fn candidate_matches_session_path(session_path: &str, candidate: &str) -> bool {
    let norm_sp = session_path.replace('\\', "/");
    let norm_sp = norm_sp.trim_start_matches("./");
    let norm_cand = candidate.replace('\\', "/");
    let norm_cand = norm_cand.trim_start_matches("./");
    if norm_sp == norm_cand {
        return true;
    }
    norm_sp
        .strip_suffix(norm_cand)
        .is_some_and(|prefix| prefix.ends_with('/'))
}

/// Resolve a candidate path against `working_dir`, expanding `file://` and
/// `~/`, stripping a duplicated repo folder prefix, checking the enclosing git
/// root, matching session tool-referenced files (so bare filenames like
/// `ui_input.rs` resolve when unambiguous), and checking unique immediate
/// workspace child directories.
pub(crate) fn resolve_verified_file_path(
    working_dir: &Path,
    candidate: &str,
    session_paths: &[String],
) -> Option<PathBuf> {
    let candidate = &crate::tui::khmer_text::unpack(candidate);
    if !looks_like_file_path_candidate(candidate) {
        return None;
    }
    let decoded = normalize_file_url_path(candidate);
    let clean = decoded.as_ref();

    // 1. Tilde expansion (`~/...`)
    if let Some(expanded) = expand_tilde_path(clean) {
        return stat_is_file_cached(&expanded).then_some(expanded);
    }

    // 2. Direct absolute path or `working_dir.join(clean)`
    let path = Path::new(clean);
    let direct = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    if stat_is_file_cached(&direct) {
        return Some(direct);
    }
    if path.is_absolute() {
        return None;
    }

    // 3. Repo-folder-prefixed path (e.g. `rayucode-v2/crates/...` inside `.../rayucode-v2`)
    if let Some(dir_name) = working_dir.file_name().and_then(|n| n.to_str())
        && let Some(stripped) = clean
            .strip_prefix(dir_name)
            .and_then(|rest| rest.strip_prefix('/'))
    {
        let joined = working_dir.join(stripped);
        if stat_is_file_cached(&joined) {
            return Some(joined);
        }
    }

    // 4. Enclosing git root (when launched from a subdirectory of a repo)
    if let Some(git_root) = find_git_root_cached(working_dir)
        && git_root != working_dir
    {
        let from_root = git_root.join(path);
        if stat_is_file_cached(&from_root) {
            return Some(from_root);
        }
    }

    // 5. Session tool-referenced paths (resolves bare filenames & short suffix
    //    paths mentioned right after Read/Edit/Write/Grep when unique)
    if !session_paths.is_empty() {
        let mut matched: Option<PathBuf> = None;
        for sp in session_paths {
            if !candidate_matches_session_path(sp, clean) {
                continue;
            }
            let sp_path = Path::new(sp);
            let resolved = if sp_path.is_absolute() {
                sp_path.to_path_buf()
            } else {
                let direct_sp = working_dir.join(sp_path);
                if stat_is_file_cached(&direct_sp) {
                    direct_sp
                } else if let Some(git_root) = find_git_root_cached(working_dir) {
                    git_root.join(sp_path)
                } else {
                    direct_sp
                }
            };
            if !stat_is_file_cached(&resolved) {
                continue;
            }
            match &matched {
                None => matched = Some(resolved),
                Some(prev) if prev == &resolved => {}
                Some(_) => {
                    // Ambiguous across multiple session files; keep checking
                    // remaining strategies only if not bare.
                    matched = None;
                    break;
                }
            }
        }
        if let Some(resolved) = matched {
            return Some(resolved);
        }
    }

    // 6. Multi-repo workspace parent (e.g. `working_dir = /home/me/work` and
    //    AI mentions `crates/foo/src/lib.rs` inside one child repo)
    if clean.contains('/') {
        let mut unique_match: Option<PathBuf> = None;
        for child in immediate_child_dirs_cached(working_dir) {
            let probe = child.join(path);
            if stat_is_file_cached(&probe) {
                if unique_match.is_some() {
                    return None;
                }
                unique_match = Some(probe);
            }
        }
        if let Some(resolved) = unique_match {
            return Some(resolved);
        }
    }

    None
}

/// Extract recently referenced workspace file paths from session tool calls so
/// bare filenames (e.g. `ui_input.rs:42`) mentioned by the assistant resolve
/// unambiguously without scanning the entire filesystem.
pub(crate) fn collect_session_file_paths(messages: &[crate::tui::DisplayMessage]) -> Vec<String> {
    const MAX_SESSION_PATHS: usize = 256;
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for msg in messages.iter().rev() {
        let Some(tc) = msg.tool_data.as_ref() else {
            continue;
        };
        for key in ["file_path", "path", "target_file", "filename"] {
            if let Some(raw) = tc.input.get(key).and_then(|v| v.as_str()) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                    paths.push(trimmed.to_string());
                    if paths.len() >= MAX_SESSION_PATHS {
                        return paths;
                    }
                }
            }
        }
        if let Some(arr) = tc.input.get("files").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(raw) = item.as_str() {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                        paths.push(trimmed.to_string());
                        if paths.len() >= MAX_SESSION_PATHS {
                            return paths;
                        }
                    }
                }
            }
        }
    }
    paths
}

/// Strip outer wrappers (`(...)`, `[...]`, `<...>`, quotes, markdown emphasis)
/// and trailing prose punctuation from a whitespace-delimited token, preserving
/// balanced `path(line)` suffixes.
fn trim_token_wrappers(token: &str) -> Option<(usize, usize)> {
    let mut start = 0usize;
    let mut end = token.len();

    while start < end {
        let first = token[start..end].chars().next()?;
        if matches!(first, '(' | '[' | '<' | '{' | '"' | '\'' | '`' | '*' | '_') {
            start += first.len_utf8();
        } else {
            break;
        }
    }

    while end > start {
        let slice = &token[start..end];
        let last = slice.chars().next_back()?;
        let strip_close_paren =
            last == ')' && slice.matches(')').count() > slice.matches('(').count();
        if strip_close_paren
            || matches!(
                last,
                ']' | '>' | '}' | '"' | '\'' | '`' | ',' | ';' | '!' | '?' | '.' | ':' | '*' | '_'
            )
        {
            end -= last.len_utf8();
        } else {
            break;
        }
    }

    (end > start).then_some((start, end))
}

/// Parse an adjacent trailing line hint such as ` (line 42)`, ` (lines 42-50)`,
/// `, line 42`, or ` line 42` immediately following a matched file token.
fn parse_trailing_line_hint(following: &str) -> Option<usize> {
    let trimmed = following.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '(' | '[' | '`' | '\'' | '"' | '*' | '_' | ':')
    });
    let rest = trimmed
        .strip_prefix("lines")
        .or_else(|| trimmed.strip_prefix("Lines"))
        .or_else(|| trimmed.strip_prefix("LINES"))
        .or_else(|| trimmed.strip_prefix("line"))
        .or_else(|| trimmed.strip_prefix("Line"))
        .or_else(|| trimmed.strip_prefix("LINE"))?;
    // Require a delimiter after "line"/"lines" so words like "linear" never match.
    let first_after = rest.chars().next()?;
    if !first_after.is_whitespace() && !matches!(first_after, ':' | '#') {
        return None;
    }
    let digits_start =
        rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '#'));
    let digits_len = digits_start
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    parse_positive_usize(&digits_start[..digits_len])
}

/// Collect a short lookahead snippet immediately following `byte_end` in
/// `spans[span_idx]`, crossing into subsequent spans on the same line so
/// `` `src/foo.rs` (line 42) `` extracts `Some(42)`.
fn trailing_context_after_token(spans: &[Span<'_>], span_idx: usize, byte_end: usize) -> String {
    const MAX_LOOKAHEAD_BYTES: usize = 32;
    let mut out = String::new();
    if let Some(span) = spans.get(span_idx) {
        let rest = &span.content.as_ref()[byte_end..];
        let take = rest.len().min(MAX_LOOKAHEAD_BYTES);
        let mut end = take;
        while end > 0 && !rest.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&rest[..end]);
    }
    for span in spans.iter().skip(span_idx + 1) {
        if out.len() >= MAX_LOOKAHEAD_BYTES {
            break;
        }
        let text = span.content.as_ref();
        let remaining = MAX_LOOKAHEAD_BYTES - out.len();
        let mut end = text.len().min(remaining);
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&text[..end]);
    }
    out
}

/// Scan rendered assistant Markdown lines, style workspace-verified file paths
/// with `file_link_color()` + underline, and return exact click hit regions.
pub(crate) fn linkify_rendered_lines(
    lines: &mut [Line<'static>],
    working_dir: &Path,
) -> Vec<PreparedFileLink> {
    linkify_rendered_lines_with_context(lines, working_dir, &[])
}

/// Same as [`linkify_rendered_lines`], also resolving bare/suffix filenames
/// against `session_paths` referenced by session tool calls.
pub(crate) fn linkify_rendered_lines_with_context(
    lines: &mut [Line<'static>],
    working_dir: &Path,
    session_paths: &[String],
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

        for (span_idx, span) in line.spans.iter().enumerate() {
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

            // Collect verified matches inside this span:
            // `(byte_start, byte_end, resolved_path_string, line_num)`.
            let mut matches: Vec<(usize, usize, String, Option<usize>)> = Vec::new();
            let mut pos = 0usize;
            while pos < text.len() {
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
                    // Try exact token first; if it begins with `@` (e.g. `@src/foo.rs`),
                    // also try stripping `@` when the raw token does not match a file.
                    let mut chosen: Option<(usize, PathBuf, Option<usize>)> = None;
                    let (path_only, line_num) = parse_file_path_with_line(candidate_full);
                    if let Some(resolved) =
                        resolve_verified_file_path(working_dir, path_only, session_paths)
                    {
                        chosen = Some((inner_s, resolved, line_num));
                    } else if let Some(after_at) = candidate_full.strip_prefix('@')
                        && !after_at.is_empty()
                    {
                        let (at_path, at_line) = parse_file_path_with_line(after_at);
                        if let Some(resolved) =
                            resolve_verified_file_path(working_dir, at_path, session_paths)
                        {
                            chosen = Some((inner_s + 1, resolved, at_line));
                        }
                    }

                    if let Some((match_inner_s, resolved_path, mut line_num)) = chosen {
                        if line_num.is_none() {
                            let lookahead = trailing_context_after_token(
                                &line.spans,
                                span_idx,
                                tok_start + inner_e,
                            );
                            line_num = parse_trailing_line_hint(&lookahead);
                        }
                        let stored_path = resolved_path
                            .strip_prefix(working_dir)
                            .map(|rel| rel.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| resolved_path.to_string_lossy().into_owned());
                        matches.push((
                            tok_start + match_inner_s,
                            tok_start + inner_e,
                            stored_path,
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

/// Project pre-wrap `PreparedFileLink`s belonging to a single unwrapped line
/// onto its wrapped display rows `wrapped_slice` (starting at `w_start`).
///
/// Because `markdown::wrap_line` preserves per-character `Style` across word
/// wraps, hanging indents, blockquotes, balanced centering, and hard mid-path
/// splits, scanning contiguous runs of `file_link_color() + UNDERLINED` spans
/// recovers exact click targets on EVERY wrapped segment of a long path.
pub(crate) fn remap_wrapped_links_for_line(
    raw_links: &[PreparedFileLink],
    wrapped_slice: &[Line<'static>],
    w_start: usize,
) -> Vec<PreparedFileLink> {
    if raw_links.is_empty() || wrapped_slice.is_empty() {
        return Vec::new();
    }
    let link_color = file_link_color();
    // Collect styled runs `(row_offset, col_start, col_width)` across all
    // wrapped rows produced by this source line.
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    for (row_offset, line) in wrapped_slice.iter().enumerate() {
        let mut col = 0usize;
        for span in &line.spans {
            let w = UnicodeWidthStr::width(span.content.as_ref());
            let is_file_link = span.style.fg == Some(link_color)
                && span.style.add_modifier.contains(Modifier::UNDERLINED);
            if is_file_link && w > 0 {
                if let Some(last) = runs.last_mut()
                    && last.0 == row_offset
                    && last.1 + last.2 == col
                {
                    last.2 += w;
                } else {
                    runs.push((row_offset, col, w));
                }
            }
            col += w;
        }
    }

    if runs.is_empty() {
        // Fallback for any pre-registered unstyled link (e.g. custom tool header).
        return raw_links
            .iter()
            .map(|link| PreparedFileLink {
                abs_line: w_start,
                ..link.clone()
            })
            .collect();
    }

    let mut out = Vec::with_capacity(runs.len().max(raw_links.len()));
    let mut run_idx = 0usize;
    let mut run_consumed = 0usize;

    for link in raw_links {
        let mut remaining = link.col_width;
        let mut matched_any = false;
        while remaining > 0 && run_idx < runs.len() {
            let (row_offset, run_col, run_w) = runs[run_idx];
            let avail = run_w.saturating_sub(run_consumed);
            if avail == 0 {
                run_idx += 1;
                run_consumed = 0;
                continue;
            }
            let take = avail.min(remaining);
            out.push(PreparedFileLink {
                abs_line: w_start + row_offset,
                col_start: run_col + run_consumed,
                col_width: take,
                path: link.path.clone(),
                line_number: link.line_number,
            });
            matched_any = true;
            remaining -= take;
            run_consumed += take;
            if run_consumed >= run_w {
                run_idx += 1;
                run_consumed = 0;
            }
        }
        if !matched_any {
            out.push(PreparedFileLink {
                abs_line: w_start,
                ..link.clone()
            });
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parse_file_path_with_line_supports_colon_col_hash_parens_and_file_urls() {
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42"),
            ("src/lib.rs", Some(42))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42:10"),
            ("src/lib.rs", Some(42))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs:42:10-45:20"),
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
            parse_file_path_with_line("src/lib.rs(33)"),
            ("src/lib.rs", Some(33))
        );
        assert_eq!(
            parse_file_path_with_line("src/lib.rs(33,8)"),
            ("src/lib.rs", Some(33))
        );
        assert_eq!(
            parse_file_path_with_line("file:///tmp/demo.rs#L12-L20"),
            ("/tmp/demo.rs", Some(12))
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
        assert_eq!(lines[0].spans[1].style.fg, Some(file_link_color()));
        assert!(
            lines[0].spans[1]
                .style
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        assert_eq!(lines[0].spans[1].style.bg, Some(Color::Rgb(45, 45, 45)));

        assert_eq!(lines[2].spans.len(), 1);
        assert_eq!(lines[2].spans[0].style.fg, None);
        assert_eq!(lines[5].spans.len(), 1);
        assert_eq!(lines[5].spans[0].style.fg, None);

        assert_eq!(links[1].abs_line, 7);
        assert_eq!(links[1].path, "src/foo.rs");
        assert_eq!(links[1].line_number, Some(5));
        assert_eq!(links[1].col_start, 5);
        assert_eq!(links[2].abs_line, 7);
        assert_eq!(links[2].path, "src/foo.rs");
        assert_eq!(links[2].line_number, Some(12));
    }

    #[test]
    fn linkify_supports_at_mentions_file_urls_parens_trailing_line_and_session_bare_names() {
        clear_path_exists_cache();
        let tmp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(tmp.path().join("crates/app/src")).unwrap();
        let target = tmp.path().join("crates/app/src/handler.rs");
        fs::write(&target, "pub fn handle() {}\n").unwrap();
        let file_url = format!("file://{}#L7", target.display());
        let session_paths = vec!["crates/app/src/handler.rs".to_string()];

        let mut lines = vec![Line::from(vec![
            Span::raw("See @crates/app/src/handler.rs:14 and "),
            Span::styled("handler.rs", Style::default().bg(Color::Rgb(45, 45, 45))),
            Span::raw(" (line 21), plus crates/app/src/handler.rs(9) and "),
            Span::raw(file_url.clone()),
        ])];

        let links = linkify_rendered_lines_with_context(&mut lines, tmp.path(), &session_paths);
        assert_eq!(links.len(), 4, "links={links:?}");
        assert_eq!(links[0].path, "crates/app/src/handler.rs");
        assert_eq!(links[0].line_number, Some(14));
        assert_eq!(links[1].path, "crates/app/src/handler.rs");
        assert_eq!(links[1].line_number, Some(21));
        assert_eq!(links[2].path, "crates/app/src/handler.rs");
        assert_eq!(links[2].line_number, Some(9));
        assert_eq!(links[3].path, "crates/app/src/handler.rs");
        assert_eq!(links[3].line_number, Some(7));
    }
}
