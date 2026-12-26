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

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathKind {
    File,
    Folder,
}

#[derive(Default)]
struct PathExistsCache {
    stat_entries: HashMap<PathBuf, (Option<PathKind>, Instant)>,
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

/// Whether a name without a folder can be a file. Any ending counts, because
/// only names that exist become links. `v1.2` and `3.5` are versions, not files.
fn has_file_name(path: &str) -> bool {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if matches!(
        base,
        "Makefile"
            | "Dockerfile"
            | "Containerfile"
            | "Justfile"
            | "Gemfile"
            | "Rakefile"
            | "Podfile"
            | "Brewfile"
            | "Procfile"
            | "Vagrantfile"
            | "Jenkinsfile"
            | "README"
            | "LICENSE"
            | "NOTICE"
            | "AUTHORS"
            | "CHANGELOG"
            | "CODEOWNERS"
    ) {
        return true;
    }
    const MAX_ENDING_LEN: usize = 16;
    base.rsplit_once('.').is_some_and(|(_, ending)| {
        ending.len() <= MAX_ENDING_LEN
            && ending.bytes().any(|b| b.is_ascii_alphabetic())
            && ending
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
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
        || normalized.trim() != normalized
        || normalized
            .chars()
            .any(|c| (c.is_whitespace() && c != ' ') || c.is_control())
    {
        return false;
    }
    // Reject bare slashes or dots (`.`, `..`, `/`)
    if normalized.bytes().all(|b| b == b'/' || b == b'.') {
        return false;
    }
    if normalized.contains('/') {
        // The name of a folder may end with a slash.
        let name = normalized.trim_end_matches('/');
        let last = name.rsplit('/').next().unwrap_or("");
        return !last.is_empty() && last != "." && last != "..";
    }
    has_file_name(normalized)
}

fn path_kind_cached(resolved: &Path) -> Option<PathKind> {
    let now = Instant::now();
    if let Ok(cache) = path_cache().lock()
        && let Some(&(kind, stamp)) = cache.stat_entries.get(resolved)
        && now.saturating_duration_since(stamp) < PATH_CACHE_TTL
    {
        return kind;
    }

    let kind = match std::fs::metadata(resolved) {
        Ok(meta) if meta.is_file() => Some(PathKind::File),
        Ok(meta) if meta.is_dir() => Some(PathKind::Folder),
        _ => None,
    };

    if let Ok(mut cache) = path_cache().lock() {
        if cache.stat_entries.len() >= PATH_CACHE_MAX_ENTRIES {
            cache.stat_entries.clear();
        }
        cache
            .stat_entries
            .insert(resolved.to_path_buf(), (kind, now));
    }
    kind
}

fn stat_is_file_cached(resolved: &Path) -> bool {
    path_kind_cached(resolved) == Some(PathKind::File)
}

/// Whether `candidate` names the file or folder at `resolved`. A folder needs a
/// slash after its first letter, so that `docs`, `/help` and `/tmp` stay text.
fn names_existing_path(resolved: &Path, candidate: &str) -> bool {
    match path_kind_cached(resolved) {
        Some(PathKind::File) => true,
        Some(PathKind::Folder) => candidate.chars().skip(1).any(|ch| ch == '/'),
        None => false,
    }
}

pub(crate) fn find_git_root_cached(working_dir: &Path) -> Option<PathBuf> {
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

/// Resolve a candidate file or folder against `working_dir`, expanding `file://` and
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
        return names_existing_path(&expanded, clean).then_some(expanded);
    }

    // 2. Direct absolute path or `working_dir.join(clean)`
    let path = Path::new(clean);
    let direct = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    if names_existing_path(&direct, clean) {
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
        if names_existing_path(&joined, clean) {
            return Some(joined);
        }
    }

    // 4. Enclosing git root (when launched from a subdirectory of a repo)
    if let Some(git_root) = find_git_root_cached(working_dir)
        && git_root != working_dir
    {
        let from_root = git_root.join(path);
        if names_existing_path(&from_root, clean) {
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
            if names_existing_path(&probe, clean) {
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

/// A path in a text: bytes to skip for a leading `@`, where it is, and its line.
type ResolvedToken = (usize, PathBuf, Option<usize>);

/// Resolves `token`, with or without an `@` in front and a line number behind.
fn resolve_token(
    token: &str,
    working_dir: &Path,
    session_paths: &[String],
) -> Option<ResolvedToken> {
    let (path, line) = parse_file_path_with_line(token);
    if let Some(resolved) = resolve_verified_file_path(working_dir, path, session_paths) {
        return Some((0, resolved, line));
    }
    let after_at = token.strip_prefix('@').filter(|rest| !rest.is_empty())?;
    let (path, line) = parse_file_path_with_line(after_at);
    let resolved = resolve_verified_file_path(working_dir, path, session_paths)?;
    Some((1, resolved, line))
}

fn folder_exists(working_dir: &Path, folder: &str) -> bool {
    let is_folder = |path: &Path| path_kind_cached(path) == Some(PathKind::Folder);
    if let Some(expanded) = expand_tilde_path(&format!("{folder}/")) {
        return is_folder(&expanded);
    }
    is_folder(&working_dir.join(folder))
        || find_git_root_cached(working_dir).is_some_and(|root| is_folder(&root.join(folder)))
}

/// Finds a file whose name goes on after a space, like `docs/My Plan.md`. `start`
/// and `first_end` are the ends of its first word. Only looks in a folder that
/// exists, and only a few words far. Returns where the name ends.
fn resolve_name_with_spaces(
    text: &str,
    start: usize,
    first_end: usize,
    working_dir: &Path,
    session_paths: &[String],
) -> Option<(usize, ResolvedToken)> {
    const MAX_MORE_WORDS: usize = 8;
    let first = &text[start..first_end];
    let (folder, _) = first.strip_prefix('@').unwrap_or(first).rsplit_once('/')?;
    if !folder_exists(working_dir, folder) {
        return None;
    }
    let mut end = first_end;
    for _ in 0..MAX_MORE_WORDS {
        let rest = text[end..].strip_prefix(' ')?;
        let word = rest.split(char::is_whitespace).next()?;
        if word.is_empty() {
            return None;
        }
        end += 1 + word.len();
        let (_, name_len) = trim_token_wrappers(&text[start..end])?;
        let name_end = start + name_len;
        if let Some(found) = resolve_token(&text[start..name_end], working_dir, session_paths)
            && stat_is_file_cached(&found.1)
        {
            return Some((name_end, found));
        }
    }
    None
}

/// A code block without a language is mostly a list of files or some output, so
/// its paths are links. Source code keeps its own colors.
fn is_plain_block(header: &str) -> bool {
    let language = header.trim().trim_end_matches("(streaming...)").trim_end();
    matches!(language, "" | "text" | "txt" | "plain" | "plaintext")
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
        if let Some(header) = frame_trimmed.strip_prefix("┌─") {
            in_code_frame = !is_plain_block(header);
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
                let Some((inner_s, inner_e)) = trim_token_wrappers(token) else {
                    continue;
                };
                let start = tok_start + inner_s;
                // Inline code is often exactly one name, like `My Plan.md`.
                let whole = (tok_start == 0 && text.contains(' '))
                    .then(|| resolve_token(text, working_dir, session_paths))
                    .flatten()
                    .filter(|(_, path, _)| stat_is_file_cached(path))
                    .map(|found| (0, text.len(), found));
                let one_word = || {
                    resolve_token(&token[inner_s..inner_e], working_dir, session_paths)
                        .map(|found| (start, tok_start + inner_e, found))
                };
                // A folder may be the beginning of a longer name: `Rayu` and
                // `Rayu Code/plan.md`.
                let found = whole.or_else(|| match one_word() {
                    Some(found) if stat_is_file_cached(&found.2.1) => Some(found),
                    other => {
                        resolve_name_with_spaces(text, start, tok_end, working_dir, session_paths)
                            .map(|(end, found)| (start, end, found))
                            .or(other)
                    }
                });
                let Some((start, end, (skip, resolved_path, mut line_num))) = found else {
                    continue;
                };
                pos = pos.max(end);
                if line_num.is_none() {
                    let lookahead = trailing_context_after_token(&line.spans, span_idx, end);
                    line_num = parse_trailing_line_hint(&lookahead);
                }
                let stored_path = resolved_path
                    .strip_prefix(working_dir)
                    .map(|rel| rel.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| resolved_path.to_string_lossy().into_owned());
                // One link per word: a line may break at the space and drop it.
                let mut word_start = start + skip;
                for word in text[word_start..end].split(' ') {
                    let word_end = word_start + word.len();
                    if !word.is_empty() {
                        matches.push((word_start, word_end, stored_path.clone(), line_num));
                    }
                    word_start = word_end + 1;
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
#[path = "ui_file_links_tests.rs"]
mod tests;
