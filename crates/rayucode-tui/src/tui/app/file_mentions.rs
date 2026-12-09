//! Workspace `@` file and folder mention parsing, indexing, and completion.
//!
//! Lets CLI/TUI users tag any workspace file or folder directly inside the
//! composer (e.g. `@src/main.rs`, `@crates/rayucode-tui/`, `@"docs/my notes.md"`),
//! matching RayuCode Desktop and VS Code's `@` mention conventions.

use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_INDEX_ENTRIES: usize = 8_000;
const MAX_SCAN_ENTRIES: usize = 30_000;
const MAX_MENTION_RESULTS: usize = 40;

/// Directories skipped during recursive workspace indexing. Users can still
/// browse into any of them explicitly by typing `@<dir>/` (handled by
/// `direct_children_for_query`).
const SKIPPED_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".cache",
    ".parcel-cache",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
    "venv",
    ".tox",
    ".gradle",
    ".DS_Store",
    "dist",
    "build",
    "coverage",
    ".rayu-worktrees",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveFileMention {
    /// Byte index of the `@` prefix in `input`.
    pub token_start: usize,
    /// Byte index immediately after the mention token (extending past `cursor`
    /// to the token boundary so mid-token edits replace cleanly).
    pub token_end: usize,
    /// Unquoted query text typed between `@` (or `@"`) and the cursor.
    pub query: String,
    /// True when the mention opened with `@"`.
    pub quoted: bool,
}

impl ActiveFileMention {
    /// Query needle passed to `highlight_command_spans` so fuzzy-matched
    /// characters in the dropdown are highlighted.
    pub(crate) fn highlight_needle(&self) -> String {
        if self.query.is_empty() {
            String::new()
        } else if self.quoted {
            format!("@\"{}", self.query)
        } else {
            format!("@{}", self.query)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkspaceMentionEntry {
    /// Workspace-relative path normalized with `/` separators and no trailing `/`.
    pub rel_path: String,
    /// Final path segment (`file_name`).
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
}

#[derive(Clone, Debug)]
pub(super) struct WorkspaceMentionCache {
    root: PathBuf,
    built_at: Instant,
    entries: Vec<WorkspaceMentionEntry>,
}

impl WorkspaceMentionCache {
    pub(super) fn is_fresh_for(&self, root: &Path) -> bool {
        self.root == root && self.built_at.elapsed() < CACHE_TTL
    }

    pub(super) fn build(root: PathBuf) -> Self {
        let entries = scan_workspace_entries(&root);
        Self {
            root,
            built_at: Instant::now(),
            entries,
        }
    }

    pub(super) fn entries(&self) -> &[WorkspaceMentionEntry] {
        &self.entries
    }
}

/// Fast pre-filter for hot repaint paths (`run_shell.rs`) to test whether
/// `input` can possibly have an active `@` file/folder mention without
/// scanning the filesystem.
pub(crate) fn has_file_mention_candidate(input: &str) -> bool {
    if !input.contains('@') {
        return false;
    }
    let bytes = input.as_bytes();
    for (idx, ch) in input.char_indices() {
        if ch == '@'
            && (idx == 0
                || input[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace))
            && idx < bytes.len()
        {
            return true;
        }
    }
    false
}

/// Return the active `@` file/folder mention at `cursor`, if any.
///
/// Matches `@query` or `@"query with spaces` when `@` is at the start of input
/// or preceded by whitespace, outside fenced code blocks and inline backticks.
/// Email addresses (`alice@example.com`) and attached provider pins
/// (`/model foo@openai`) are intentionally ignored.
pub(crate) fn active_file_mention_before_cursor(
    input: &str,
    cursor: usize,
) -> Option<ActiveFileMention> {
    let cursor = cursor.min(input.len());
    if !input.is_char_boundary(cursor) || !input[..cursor].contains('@') {
        return None;
    }

    let prefix = &input[..cursor];
    let mut in_backticks = false;
    let mut in_fenced_code = false;
    let mut line_start = true;
    let mut active_start: Option<(usize, bool)> = None;

    let mut iter = prefix.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if in_fenced_code {
            if line_start && ch == '`' && prefix[idx..].starts_with("```") {
                iter.next();
                iter.next();
                in_fenced_code = false;
                line_start = false;
                continue;
            }
            line_start = ch == '\n';
            continue;
        }

        if ch == '`' {
            if line_start && prefix[idx..].starts_with("```") {
                iter.next();
                iter.next();
                in_fenced_code = true;
                active_start = None;
                line_start = false;
                continue;
            }
            in_backticks = !in_backticks;
            active_start = None;
            line_start = false;
            continue;
        }

        if in_backticks {
            line_start = ch == '\n';
            continue;
        }

        if let Some((start, quoted)) = active_start {
            if quoted {
                if ch == '\\' {
                    // Consume escaped char inside quoted mention.
                    if let Some((_, next_ch)) = iter.next() {
                        line_start = next_ch == '\n';
                    }
                    continue;
                }
                if ch == '"' || ch == '\n' {
                    active_start = None;
                }
            } else if ch.is_whitespace() || ch == '@' || ch == '"' {
                active_start = None;
                // A fresh `@` right after whitespace can start a new mention below.
                if ch == '@'
                    && prefix[..idx]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace)
                {
                    let is_quoted = iter.peek().is_some_and(|(_, next)| *next == '"');
                    if is_quoted {
                        iter.next();
                    }
                    active_start = Some((idx, is_quoted));
                }
            }
            line_start = ch == '\n';
            // Prevent unused binding warning.
            let _ = start;
            continue;
        }

        if ch == '@'
            && (idx == 0
                || prefix[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace))
        {
            let is_quoted = iter.peek().is_some_and(|(_, next)| *next == '"');
            if is_quoted {
                iter.next();
            }
            active_start = Some((idx, is_quoted));
        }
        line_start = ch == '\n';
    }

    let (token_start, quoted) = active_start?;
    let query_start = token_start + if quoted { 2 } else { 1 };
    let raw_query = &input[query_start..cursor];
    let query = if quoted {
        unescape_quoted_mention(raw_query)
    } else {
        raw_query.to_string()
    };

    let tail = &input[cursor..];
    let token_end = if quoted {
        let mut escaped = false;
        let mut end = input.len();
        for (offset, ch) in tail.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                end = cursor + offset + ch.len_utf8();
                break;
            }
            if ch == '\n' {
                end = cursor + offset;
                break;
            }
        }
        end
    } else {
        tail.char_indices()
            .find_map(|(offset, ch)| {
                (ch.is_whitespace() || ch == '@' || ch == '"').then_some(cursor + offset)
            })
            .unwrap_or(input.len())
    };

    Some(ActiveFileMention {
        token_start,
        token_end,
        query,
        quoted,
    })
}

/// Find character-index ranges of all non-empty `@path` / `@"path with spaces"`
/// mention tokens in `input` for composer syntax highlighting.
pub(crate) fn find_file_mention_char_ranges(input: &str) -> Vec<Range<usize>> {
    if !input.contains('@') {
        return Vec::new();
    }

    let mut ranges = Vec::new();
    let mut in_backticks = false;
    let mut in_fenced_code = false;
    let mut line_start = true;

    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        if in_fenced_code {
            if line_start && ch == '`' && input[byte_idx..].starts_with("```") {
                i += 3;
                in_fenced_code = false;
                line_start = false;
                continue;
            }
            line_start = ch == '\n';
            i += 1;
            continue;
        }

        if ch == '`' {
            if line_start && input[byte_idx..].starts_with("```") {
                i += 3;
                in_fenced_code = true;
                line_start = false;
                continue;
            }
            in_backticks = !in_backticks;
            line_start = false;
            i += 1;
            continue;
        }

        if in_backticks {
            line_start = ch == '\n';
            i += 1;
            continue;
        }

        let preceded_by_ws = i == 0 || chars[i - 1].1.is_whitespace();
        if ch == '@' && preceded_by_ws {
            let start_char = i;
            if i + 1 < chars.len() && chars[i + 1].1 == '"' {
                let mut j = i + 2;
                let mut escaped = false;
                while j < chars.len() {
                    let c = chars[j].1;
                    if escaped {
                        escaped = false;
                        j += 1;
                        continue;
                    }
                    if c == '\\' {
                        escaped = true;
                        j += 1;
                        continue;
                    }
                    if c == '"' {
                        j += 1;
                        break;
                    }
                    if c == '\n' {
                        break;
                    }
                    j += 1;
                }
                if j > start_char + 2 {
                    ranges.push(start_char..j);
                }
                i = j;
                line_start = false;
                continue;
            } else {
                let mut j = i + 1;
                while j < chars.len() {
                    let c = chars[j].1;
                    if c.is_whitespace() || c == '@' || c == '"' {
                        break;
                    }
                    j += 1;
                }
                if j > start_char + 1 {
                    ranges.push(start_char..j);
                }
                i = j;
                line_start = false;
                continue;
            }
        }

        line_start = ch == '\n';
        i += 1;
    }

    ranges
}

/// Format a workspace-relative file or folder path as an `@` mention token.
/// Mirrors `formatWorkspaceMention` in Desktop/VS Code (`composer-context.ts`).
pub(crate) fn format_workspace_mention(path: &str, is_dir: bool) -> String {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    let reference = if is_dir {
        format!("{trimmed}/")
    } else {
        trimmed.to_string()
    };
    let needs_quotes = reference
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '@');
    if needs_quotes {
        let escaped = reference.replace('\\', "\\\\").replace('"', "\\\"");
        format!("@\"{escaped}\"")
    } else {
        format!("@{reference}")
    }
}

/// True when a formatted mention token represents a directory (`@dir/` or `@"my dir/"`).
pub(crate) fn formatted_mention_is_dir(token: &str) -> bool {
    if let Some(inner) = token.strip_prefix("@\"").and_then(|s| s.strip_suffix('"')) {
        inner.ends_with('/')
    } else {
        token.ends_with('/')
    }
}

fn unescape_quoted_mention(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Default)]
struct SimpleGitignore {
    exact_names: HashSet<String>,
    exact_rel_paths: HashSet<String>,
    suffix_exts: Vec<String>,
}

impl SimpleGitignore {
    fn load(root: &Path) -> Self {
        let mut rules = Self::default();
        let Ok(content) = std::fs::read_to_string(root.join(".gitignore")) else {
            return rules;
        };
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                continue;
            }
            let pattern = line.trim_start_matches('/').trim_end_matches('/');
            if pattern.is_empty() {
                continue;
            }
            if let Some(suffix) = pattern.strip_prefix('*') {
                if !suffix.is_empty() && !suffix.contains(['*', '?', '[', '/']) {
                    rules.suffix_exts.push(suffix.to_string());
                }
                continue;
            }
            if pattern.contains(['*', '?', '[']) {
                continue;
            }
            if pattern.contains('/') {
                rules.exact_rel_paths.insert(pattern.to_string());
            } else {
                rules.exact_names.insert(pattern.to_string());
            }
        }
        rules
    }

    fn is_ignored(&self, name: &str, rel_path: &str) -> bool {
        if self.exact_names.contains(name) || self.exact_rel_paths.contains(rel_path) {
            return true;
        }
        self.suffix_exts.iter().any(|ext| name.ends_with(ext))
    }
}

/// Walk `root` breadth-first so top-level folders and files are always indexed
/// first even in very large repositories.
pub(super) fn scan_workspace_entries(root: &Path) -> Vec<WorkspaceMentionEntry> {
    let gitignore = SimpleGitignore::load(root);
    let mut entries = Vec::new();
    let mut queue: VecDeque<(PathBuf, String, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), String::new(), 0));
    let mut scanned = 0usize;

    while let Some((dir_path, rel_prefix, depth)) = queue.pop_front() {
        let Ok(read_dir) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        let mut children: Vec<_> = read_dir.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());

        for child in children {
            scanned += 1;
            if scanned > MAX_SCAN_ENTRIES || entries.len() >= MAX_INDEX_ENTRIES {
                return entries;
            }
            let name_os = child.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if SKIPPED_DIR_NAMES.contains(&name) {
                continue;
            }
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let rel_path = if rel_prefix.is_empty() {
                name.to_string()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if gitignore.is_ignored(name, &rel_path) {
                continue;
            }
            let is_dir = file_type.is_dir();
            if !is_dir && !file_type.is_file() {
                continue;
            }
            entries.push(WorkspaceMentionEntry {
                rel_path: rel_path.clone(),
                name: name.to_string(),
                is_dir,
                depth,
            });
            if is_dir {
                queue.push_back((child.path(), rel_path, depth + 1));
            }
        }
    }

    entries
}

/// On-demand direct directory listing when the user types an explicit path
/// prefix containing `/` (e.g. `@crates/rayucode-tui/` or `@dist/`), allowing
/// navigation into skipped build directories or deep folders beyond the index cap.
fn direct_children_for_query(root: &Path, normalized_query: &str) -> Vec<WorkspaceMentionEntry> {
    let Some((parent_raw, _)) = normalized_query.rsplit_once('/') else {
        return Vec::new();
    };
    let parent_rel = parent_raw.trim_matches('/');
    if parent_rel.is_empty() {
        return Vec::new();
    }
    let rel_path_obj = Path::new(parent_rel);
    if rel_path_obj.is_absolute()
        || rel_path_obj
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Vec::new();
    }

    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let candidate_dir = root.join(rel_path_obj);
    let Ok(canonical_dir) = std::fs::canonicalize(&candidate_dir) else {
        return Vec::new();
    };
    if !canonical_dir.starts_with(&canonical_root) || !canonical_dir.is_dir() {
        return Vec::new();
    }

    let depth = parent_rel.matches('/').count();
    let mut results = Vec::new();
    if let Some(dir_name) = parent_rel.rsplit('/').next() {
        results.push(WorkspaceMentionEntry {
            rel_path: parent_rel.to_string(),
            name: dir_name.to_string(),
            is_dir: true,
            depth,
        });
    }

    let Ok(read_dir) = std::fs::read_dir(&canonical_dir) else {
        return results;
    };
    let mut children: Vec<_> = read_dir.flatten().collect();
    children.sort_by_key(|entry| entry.file_name());
    for child in children.into_iter().take(256) {
        let name_os = child.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name == ".git" {
            continue;
        }
        let Ok(file_type) = child.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let is_dir = file_type.is_dir();
        if !is_dir && !file_type.is_file() {
            continue;
        }
        results.push(WorkspaceMentionEntry {
            rel_path: format!("{parent_rel}/{name}"),
            name: name.to_string(),
            is_dir,
            depth: depth + 1,
        });
    }
    results
}

/// Rank workspace files and folders against an active `@` mention query.
pub(super) fn rank_workspace_mentions(
    root: &Path,
    indexed: &[WorkspaceMentionEntry],
    query: &str,
) -> Vec<(String, &'static str)> {
    let normalized = query.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    let q = normalized.to_lowercase();
    let q_no_slash = q.trim_end_matches('/');
    let dir_drilldown = q.ends_with('/') && !q_no_slash.is_empty();

    let extra = direct_children_for_query(root, normalized);
    let mut seen = HashSet::new();
    let mut combined: Vec<&WorkspaceMentionEntry> = Vec::with_capacity(indexed.len() + extra.len());
    for entry in indexed {
        if seen.insert((entry.rel_path.as_str(), entry.is_dir)) {
            combined.push(entry);
        }
    }
    for entry in &extra {
        if seen.insert((entry.rel_path.as_str(), entry.is_dir)) {
            combined.push(entry);
        }
    }

    if q.is_empty() {
        combined.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| b.is_dir.cmp(&a.is_dir))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        return combined
            .into_iter()
            .take(MAX_MENTION_RESULTS)
            .map(|entry| {
                (
                    format_workspace_mention(&entry.rel_path, entry.is_dir),
                    if entry.is_dir { "Folder" } else { "File" },
                )
            })
            .collect();
    }

    let parent_depth = q_no_slash.matches('/').count();
    let mut scored: Vec<(u8, i32, usize, bool, &WorkspaceMentionEntry)> = Vec::new();
    for entry in combined {
        let rel_lower = entry.rel_path.to_lowercase();
        let name_lower = entry.name.to_lowercase();

        let (bucket, score) = if dir_drilldown {
            if entry.is_dir && rel_lower == q_no_slash {
                (6, i32::MAX)
            } else if rel_lower.starts_with(&q) {
                let b = if entry.depth == parent_depth + 1 {
                    5
                } else {
                    4
                };
                (b, i32::MAX)
            } else {
                continue;
            }
        } else if rel_lower == q_no_slash || name_lower == q_no_slash {
            (5, i32::MAX)
        } else if name_lower.starts_with(&q) {
            (4, i32::MAX)
        } else if rel_lower.starts_with(&q) {
            (4, i32::MAX - 1)
        } else if name_lower.contains(&q) {
            (3, i32::MAX)
        } else if rel_lower.contains(&q) {
            (2, i32::MAX)
        } else if let Some(fuzzy) = crate::tui::fuzzy::fuzzy_score(&q, &rel_lower) {
            (1, fuzzy)
        } else {
            continue;
        };

        scored.push((bucket, score, entry.depth, entry.is_dir, entry));
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| a.4.rel_path.len().cmp(&b.4.rel_path.len()))
            .then_with(|| a.4.rel_path.cmp(&b.4.rel_path))
    });

    scored
        .into_iter()
        .take(MAX_MENTION_RESULTS)
        .map(|(_, _, _, _, entry)| {
            (
                format_workspace_mention(&entry.rel_path, entry.is_dir),
                if entry.is_dir { "Folder" } else { "File" },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_mention_parses_start_whitespace_multiline_and_quoted_paths() {
        let m = active_file_mention_before_cursor("@src/ma", 7).expect("start mention");
        assert_eq!(m.token_start, 0);
        assert_eq!(m.token_end, 7);
        assert_eq!(m.query, "src/ma");
        assert!(!m.quoted);

        let text = "please check @crates/tui and fix";
        let cursor = "please check @crates/".len();
        let m = active_file_mention_before_cursor(text, cursor).expect("mid-sentence mention");
        assert_eq!(m.token_start, "please check ".len());
        assert_eq!(m.token_end, "please check @crates/tui".len());
        assert_eq!(m.query, "crates/");

        let multiline = "line one\n@README";
        let m = active_file_mention_before_cursor(multiline, multiline.len())
            .expect("multiline mention");
        assert_eq!(m.token_start, "line one\n".len());
        assert_eq!(m.query, "README");

        let quoted = "open @\"my folder/sub";
        let m = active_file_mention_before_cursor(quoted, quoted.len()).expect("quoted mention");
        assert_eq!(m.token_start, "open ".len());
        assert_eq!(m.token_end, quoted.len());
        assert_eq!(m.query, "my folder/sub");
        assert!(m.quoted);
    }

    #[test]
    fn active_mention_ignores_emails_provider_pins_and_code() {
        assert!(active_file_mention_before_cursor("alice@example.com", 17).is_none());
        assert!(active_file_mention_before_cursor("/model openrouter/foo@openai", 28).is_none());
        assert!(active_file_mention_before_cursor("`@decorator`", 10).is_none());
        assert!(active_file_mention_before_cursor("```\n@not_a_mention", 18).is_none());
        assert!(active_file_mention_before_cursor("@src/main.rs ", 13).is_none());
    }

    #[test]
    fn format_workspace_mention_handles_files_folders_and_spaces() {
        assert_eq!(
            format_workspace_mention("src/main.rs", false),
            "@src/main.rs"
        );
        assert_eq!(format_workspace_mention("crates/tui", true), "@crates/tui/");
        assert_eq!(
            format_workspace_mention("my docs/plan 1.md", false),
            "@\"my docs/plan 1.md\""
        );
        assert_eq!(
            format_workspace_mention("my folder", true),
            "@\"my folder/\""
        );
        assert!(formatted_mention_is_dir("@crates/tui/"));
        assert!(formatted_mention_is_dir("@\"my folder/\""));
        assert!(!formatted_mention_is_dir("@src/main.rs"));
    }

    #[test]
    fn scan_and_rank_finds_files_empty_folders_spaces_and_on_demand_ignored_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/cli")).unwrap();
        std::fs::create_dir_all(root.join("empty_folder")).unwrap();
        std::fs::create_dir_all(root.join("my notes")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();
        std::fs::create_dir_all(root.join("ignored_dir")).unwrap();
        std::fs::write(root.join("ignored_dir/secret.txt"), "skip").unwrap();
        std::fs::write(root.join("debug.log"), "skip").unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("src/cli/login.rs"), "// login").unwrap();
        std::fs::write(root.join("my notes/spec doc.md"), "# spec").unwrap();
        std::fs::write(root.join("target/debug/out.bin"), "bin").unwrap();

        let entries = scan_workspace_entries(root);
        let paths: Vec<(&str, bool)> = entries
            .iter()
            .map(|e| (e.rel_path.as_str(), e.is_dir))
            .collect();
        assert!(paths.contains(&("src", true)));
        assert!(paths.contains(&("src/cli", true)));
        assert!(paths.contains(&("empty_folder", true)));
        assert!(paths.contains(&("my notes", true)));
        assert!(paths.contains(&("src/cli/login.rs", false)));
        assert!(paths.contains(&("my notes/spec doc.md", false)));
        assert!(paths.contains(&(".gitignore", false)));
        assert!(
            !paths
                .iter()
                .any(|(p, _)| *p == ".git" || p.starts_with(".git/"))
        );
        assert!(!paths.iter().any(|(p, _)| p.starts_with("target")));
        assert!(!paths.iter().any(|(p, _)| p.starts_with("ignored_dir")));
        assert!(!paths.iter().any(|(p, _)| *p == "debug.log"));

        // Empty query shows top-level folders first, then top-level files.
        let root_ranked = rank_workspace_mentions(root, &entries, "");
        assert_eq!(root_ranked[0].1, "Folder");
        assert!(
            root_ranked
                .iter()
                .any(|(p, d)| p == "@empty_folder/" && *d == "Folder")
        );
        assert!(
            root_ranked
                .iter()
                .any(|(p, d)| p == "@Cargo.toml" && *d == "File")
        );

        // Query finds nested file and spaces-quoted file.
        let login = rank_workspace_mentions(root, &entries, "login");
        assert_eq!(login[0], ("@src/cli/login.rs".to_string(), "File"));

        let spaced = rank_workspace_mentions(root, &entries, "spec doc");
        assert_eq!(spaced[0], ("@\"my notes/spec doc.md\"".to_string(), "File"));

        // Explicit drill-down into a normally-skipped dir (`target/debug/`) works on demand.
        let drilled = rank_workspace_mentions(root, &entries, "target/debug/");
        assert!(
            drilled
                .iter()
                .any(|(p, d)| p == "@target/debug/out.bin" && *d == "File")
        );

        // Traversal outside workspace is rejected.
        let escaped = rank_workspace_mentions(root, &entries, "../");
        assert!(escaped.is_empty());
    }

    #[test]
    fn find_file_mention_char_ranges_marks_tags_and_skips_emails_and_code() {
        let input = "check @src/main.rs and @\"my dir/a.txt\" not a@b.com or `@code`";
        let ranges = find_file_mention_char_ranges(input);
        let tokens: Vec<String> = ranges
            .into_iter()
            .map(|r| input.chars().skip(r.start).take(r.len()).collect())
            .collect();
        assert_eq!(tokens, vec!["@src/main.rs", "@\"my dir/a.txt\""]);
    }
}
