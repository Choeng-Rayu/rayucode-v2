//! Antigravity (`agy`) session discovery.
//!
//! Antigravity indexes conversations in `<store>/conversation_summaries.db`
//! (SQLite, kept open by Antigravity in WAL mode) and writes each transcript to
//! `<store>/brain/<id>/.system_generated/logs/transcript_full.jsonl`.
//!
//! The index is read-only here: opened with `SQLITE_OPEN_READ_ONLY` and a short
//! busy timeout, never written. When the index is missing, locked or has an
//! unexpected schema, discovery falls back to scanning `brain/` directly. The
//! fallback cannot read parent links, so it keeps only transcripts whose head
//! holds a user prompt. Subagent runs almost always start from a planner step
//! (on real data 113 of 114 do), so a rare subagent may still be listed.

use super::{ExternalSessionSummary, file_len_opt, file_modified_ms, path_basename_string};
use chrono::{DateTime, NaiveDateTime, Utc};
use rayucode_import_core::{
    ANTIGRAVITY_SOURCE, AntigravityConversationMeta, antigravity_default_title,
    antigravity_file_uri_to_path, antigravity_transcript_path, imported_antigravity_session_id,
    parse_antigravity_transcript, truncate_title_text,
};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SUMMARIES_DB: &str = "conversation_summaries.db";
const INDEX_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const FALLBACK_PEEK_LINES: usize = 64;

/// One row of Antigravity's conversation index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityIndexRow {
    pub conversation_id: String,
    pub title: Option<String>,
    pub working_dir: Option<String>,
    pub updated_at_ms: Option<i64>,
    pub is_subagent: bool,
    pub step_count: i64,
}

/// Conversation ids become path components (`brain/<id>/...`), so reject
/// anything that could leave the store.
fn is_safe_conversation_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

/// Parse Antigravity's `datetime` text (`2026-11-30 12:08:01.286026517+00:00`).
/// The Go zero time (`0001-01-01 ...`) means "unset".
fn parse_index_time(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("0001-01-01") {
        return None;
    }
    DateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f%:z")
        .or_else(|_| DateTime::parse_from_rfc3339(raw))
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|naive| naive.and_utc())
        })
}

/// First `file://` workspace in the JSON array stored in `workspace_uris`.
fn first_workspace_dir(raw: &str) -> Option<String> {
    let uris: Vec<String> = serde_json::from_str(raw).ok()?;
    uris.iter()
        .find_map(|uri| antigravity_file_uri_to_path(uri))
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Read every row of `<store>/conversation_summaries.db`.
/// Returns `None` when the index cannot be used, so callers fall back to `brain/`.
pub(crate) fn read_antigravity_index(store_dir: &Path) -> Option<Vec<AntigravityIndexRow>> {
    let db_path = store_dir.join(SUMMARIES_DB);
    if !db_path.is_file() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(INDEX_BUSY_TIMEOUT).ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, title, preview, step_count, last_modified_time, \
             last_user_input_time, workspace_uris, parent_conversation_id \
             FROM conversation_summaries",
        )
        .ok()?;
    let rows = stmt
        .query_map([], |row| {
            let text = |idx: usize| -> rusqlite::Result<String> {
                Ok(row.get::<_, Option<String>>(idx)?.unwrap_or_default())
            };
            let conversation_id = text(0)?;
            let preview = text(2)?;
            let title = non_empty(text(1)?).or_else(|| non_empty(preview));
            let step_count = row.get::<_, Option<i64>>(3)?.unwrap_or(0);
            let last_user_input = text(5)?;
            let updated_at =
                parse_index_time(&text(4)?).or_else(|| parse_index_time(&last_user_input));
            let working_dir = first_workspace_dir(&text(6)?);
            let is_subagent = !text(7)?.trim().is_empty();
            Ok(AntigravityIndexRow {
                conversation_id: conversation_id.trim().to_string(),
                title: title.map(|t| truncate_title_text(&t, 72)),
                working_dir,
                updated_at_ms: updated_at.map(|dt| dt.timestamp_millis()),
                is_subagent,
                step_count,
            })
        })
        .ok()?;
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(row) if is_safe_conversation_id(&row.conversation_id) => out.push(row),
            Ok(_) => {}
            // A row that fails to decode means the schema changed under us;
            // the brain/ scan is safer than a partial index.
            Err(_) => return None,
        }
    }
    Some(out)
}

/// True when the transcript head holds a real user prompt.
fn transcript_has_user_input(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    BufReader::new(file)
        .split(b'\n')
        .take(FALLBACK_PEEK_LINES)
        .map_while(Result::ok)
        .any(|line| {
            serde_json::from_slice::<serde_json::Value>(line.trim_ascii())
                .ok()
                .is_some_and(|value| {
                    value.get("type").and_then(|v| v.as_str()) == Some("USER_INPUT")
                })
        })
}

fn brain_conversation_ids(store_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(store_dir.join("brain")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect()
}

struct Candidate {
    id: String,
    path: PathBuf,
    meta: AntigravityConversationMeta,
    updated_at_ms: i64,
    store_name: Option<String>,
}

fn store_candidates(store_dir: &Path) -> Vec<Candidate> {
    let store_name = path_basename_string(&store_dir.to_string_lossy());
    let make = |id: String, meta: AntigravityConversationMeta, updated: Option<i64>| {
        let path = antigravity_transcript_path(store_dir, &id);
        if !path.is_file() {
            return None;
        }
        let updated_at_ms = updated.or_else(|| file_modified_ms(&path))?;
        Some(Candidate {
            id,
            path,
            meta,
            updated_at_ms,
            store_name: store_name.clone(),
        })
    };
    if let Some(rows) = read_antigravity_index(store_dir) {
        return rows
            .into_iter()
            .filter(|row| !row.is_subagent && row.step_count > 0)
            .filter_map(|row| {
                let meta = AntigravityConversationMeta {
                    title: row.title,
                    working_dir: row.working_dir,
                    updated_at: row
                        .updated_at_ms
                        .and_then(DateTime::<Utc>::from_timestamp_millis),
                };
                make(row.conversation_id, meta, row.updated_at_ms)
            })
            .collect();
    }
    brain_conversation_ids(store_dir)
        .into_iter()
        .filter_map(|id| make(id, AntigravityConversationMeta::default(), None))
        .filter(|candidate| transcript_has_user_input(&candidate.path))
        .collect()
}

/// Index metadata for one conversation, used when importing a single session.
pub(crate) fn antigravity_meta_for(
    store_dirs: &[PathBuf],
    transcript_path: &Path,
    conversation_id: &str,
) -> AntigravityConversationMeta {
    // brain/<id>/.system_generated/logs/transcript_full.jsonl -> store dir
    let store = transcript_path.ancestors().nth(5).map(Path::to_path_buf);
    let candidates = store.into_iter().chain(store_dirs.iter().cloned());
    for store_dir in candidates {
        if let Some(rows) = read_antigravity_index(&store_dir)
            && let Some(row) = rows
                .into_iter()
                .find(|r| r.conversation_id == conversation_id)
        {
            return AntigravityConversationMeta {
                title: row.title,
                working_dir: row.working_dir,
                updated_at: row
                    .updated_at_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis),
            };
        }
    }
    AntigravityConversationMeta::default()
}

/// Find the transcript for `conversation_id` in the given stores (first match wins).
pub(crate) fn find_antigravity_transcript(
    store_dirs: &[PathBuf],
    conversation_id: &str,
) -> Option<PathBuf> {
    let id = conversation_id.trim();
    if !is_safe_conversation_id(id) {
        return None;
    }
    store_dirs
        .iter()
        .map(|store| antigravity_transcript_path(store, id))
        .find(|path| path.is_file())
}

/// Discover top-level Antigravity conversations across `store_dirs`.
///
/// Rows are ranked by index time first, so at most `scan_limit` transcripts are
/// opened. A conversation present in several stores is reported once, from the
/// most recently updated copy.
pub(crate) fn discover_antigravity_sessions(
    store_dirs: &[PathBuf],
    scan_limit: usize,
) -> Vec<ExternalSessionSummary> {
    ranked_candidates(store_dirs, scan_limit)
        .into_iter()
        .filter_map(summary_from_candidate)
        .collect()
}

/// Load the newest top-level Antigravity conversations as flat search records.
///
/// Uses the same index-first, deduplicated candidate list as discovery, so
/// session search and the picker agree on which conversations exist. Returns
/// the records and the number of transcripts that failed to parse.
pub fn load_antigravity_external_records(
    store_dirs: &[PathBuf],
    scan_limit: usize,
    include_tools: bool,
) -> (Vec<rayucode_import_core::ExternalSessionRecord>, usize) {
    let mut records = Vec::new();
    let mut parse_errors = 0;
    for candidate in ranked_candidates(store_dirs, scan_limit) {
        match rayucode_import_core::load_antigravity_external_session(
            &candidate.path,
            include_tools,
            Some(&candidate.meta),
        ) {
            Ok(Some(record)) => records.push(record),
            Ok(None) => {}
            Err(_) => parse_errors += 1,
        }
    }
    (records, parse_errors)
}

fn ranked_candidates(store_dirs: &[PathBuf], scan_limit: usize) -> Vec<Candidate> {
    let mut by_id: HashMap<String, Candidate> = HashMap::new();
    for store_dir in store_dirs.iter().filter(|dir| dir.is_dir()) {
        for candidate in store_candidates(store_dir) {
            match by_id.get(&candidate.id) {
                Some(existing) if existing.updated_at_ms >= candidate.updated_at_ms => {}
                _ => {
                    by_id.insert(candidate.id.clone(), candidate);
                }
            }
        }
    }
    let mut candidates: Vec<Candidate> = by_id.into_values().collect();
    candidates.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    candidates.truncate(scan_limit);
    candidates
}

fn summary_from_candidate(candidate: Candidate) -> Option<ExternalSessionSummary> {
    let needs_transcript = candidate.meta.title.is_none();
    let transcript = needs_transcript
        .then(|| parse_antigravity_transcript(&candidate.path).ok())
        .flatten();
    if let Some(transcript) = &transcript
        && !transcript.has_conversation()
    {
        return None;
    }
    let title = candidate
        .meta
        .title
        .clone()
        .or_else(|| {
            transcript
                .as_ref()
                .and_then(|t| t.first_user_text())
                .map(|text| truncate_title_text(text, 72))
        })
        .unwrap_or_else(|| antigravity_default_title(&candidate.id));
    let created_at_ms = transcript
        .as_ref()
        .and_then(|t| t.created_at)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(candidate.updated_at_ms);
    Some(ExternalSessionSummary {
        source: ANTIGRAVITY_SOURCE.to_string(),
        imported_session_id: imported_antigravity_session_id(&candidate.id),
        external_path: candidate.path.to_string_lossy().to_string(),
        transcript_bytes: file_len_opt(&candidate.path),
        external_session_id: candidate.id,
        title,
        working_dir: candidate.meta.working_dir,
        external_project_name: candidate.store_name,
        created_at_ms: created_at_ms.min(candidate.updated_at_ms),
        updated_at_ms: candidate.updated_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const USER_LINE: &str = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T09:14:30Z","content":"<USER_REQUEST>\nhello agy\n</USER_REQUEST>"}"#;
    const PLANNER_LINE: &str = r#"{"step_index":0,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T09:14:30Z","content":"subagent work"}"#;

    fn write_transcript(store: &Path, id: &str, lines: &[&str]) {
        let path = antigravity_transcript_path(store, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    fn create_index(store: &Path, rows: &[(&str, &str, i64, &str, &str, &str)]) {
        let conn = rusqlite::Connection::open(store.join(SUMMARIES_DB)).unwrap();
        conn.execute_batch(
            "CREATE TABLE `conversation_summaries` (`conversation_id` text,`title` text NOT NULL DEFAULT \"\",\
             `preview` text NOT NULL DEFAULT \"\",`step_count` integer NOT NULL DEFAULT 0,\
             `last_modified_time` datetime NOT NULL,`workspace_uris` text NOT NULL,\
             `parent_conversation_id` text NOT NULL DEFAULT \"\",`last_user_input_time` datetime NOT NULL,\
             PRIMARY KEY (`conversation_id`));",
        )
        .unwrap();
        for (id, title, steps, modified, workspaces, parent) in rows {
            conn.execute(
                "INSERT INTO conversation_summaries (conversation_id,title,step_count,last_modified_time,\
                 workspace_uris,parent_conversation_id,last_user_input_time) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                rusqlite::params![id, title, steps, modified, workspaces, parent, "0001-01-01 00:00:00+00:00"],
            )
            .unwrap();
        }
    }

    #[test]
    fn index_time_parsing_handles_go_format_and_zero_time() {
        let dt = parse_index_time("2026-11-30 12:08:01.286026517+00:00").unwrap();
        assert_eq!(dt.timestamp(), 1_796_040_481);
        assert!(parse_index_time("0001-01-01 00:00:00+00:00").is_none());
        assert!(parse_index_time("").is_none());
        assert!(parse_index_time("2026-11-30T12:08:01Z").is_some());
    }

    #[test]
    fn workspace_uri_list_yields_first_local_dir() {
        assert_eq!(
            first_workspace_dir(r#"["file:///home/u/my%20repo","file:///other"]"#).as_deref(),
            Some("/home/u/my repo")
        );
        assert_eq!(first_workspace_dir("[]"), None);
        assert_eq!(first_workspace_dir("not json"), None);
    }

    #[test]
    fn index_hides_subagents_and_empty_rows_and_keeps_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("antigravity-cli");
        std::fs::create_dir_all(&store).unwrap();
        create_index(
            &store,
            &[
                (
                    "top",
                    "Top title",
                    5,
                    "2026-11-30 12:00:00.5+00:00",
                    r#"["file:///repo"]"#,
                    "",
                ),
                (
                    "sub",
                    "",
                    3,
                    "2026-11-30 13:00:00+00:00",
                    r#"["file:///repo"]"#,
                    "top",
                ),
                ("empty", "", 0, "2026-11-30 14:00:00+00:00", "[]", ""),
                ("nofile", "x", 4, "2026-11-30 15:00:00+00:00", "[]", ""),
            ],
        );
        write_transcript(&store, "top", &[USER_LINE]);
        write_transcript(&store, "sub", &[PLANNER_LINE]);
        write_transcript(&store, "empty", &[USER_LINE]);

        let found = discover_antigravity_sessions(std::slice::from_ref(&store), 50);
        assert_eq!(found.len(), 1);
        let s = &found[0];
        assert_eq!(s.source, "antigravity");
        assert_eq!(s.external_session_id, "top");
        assert_eq!(s.imported_session_id, "imported_antigravity_top");
        assert_eq!(s.title, "Top title");
        assert_eq!(s.working_dir.as_deref(), Some("/repo"));
        assert_eq!(s.external_project_name.as_deref(), Some("antigravity-cli"));
        assert_eq!(
            s.updated_at_ms,
            parse_index_time("2026-11-30 12:00:00.5+00:00")
                .unwrap()
                .timestamp_millis()
        );
        assert!(
            s.external_path
                .ends_with("brain/top/.system_generated/logs/transcript_full.jsonl")
        );
    }

    #[test]
    fn missing_index_falls_back_to_brain_scan_and_skips_subagent_shaped_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("antigravity");
        write_transcript(&store, "a1", &[USER_LINE]);
        write_transcript(&store, "s1", &[PLANNER_LINE]);
        let found = discover_antigravity_sessions(std::slice::from_ref(&store), 50);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].external_session_id, "a1");
        assert_eq!(found[0].title, "hello agy");
        assert_eq!(found[0].working_dir, None);
    }

    #[test]
    fn broken_index_falls_back_to_brain_scan() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("antigravity-cli");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join(SUMMARIES_DB), b"not a sqlite file").unwrap();
        write_transcript(&store, "a1", &[USER_LINE]);
        let found = discover_antigravity_sessions(std::slice::from_ref(&store), 50);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn same_conversation_in_two_stores_is_reported_once_newest_wins_and_limit_applies() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("antigravity-cli");
        let ide = dir.path().join("antigravity");
        std::fs::create_dir_all(&cli).unwrap();
        std::fs::create_dir_all(&ide).unwrap();
        create_index(
            &cli,
            &[
                ("dup", "old", 2, "2026-11-01 00:00:00+00:00", "[]", ""),
                ("other", "other", 2, "2026-10-01 00:00:00+00:00", "[]", ""),
            ],
        );
        create_index(
            &ide,
            &[("dup", "new", 2, "2026-11-02 00:00:00+00:00", "[]", "")],
        );
        for store in [&cli, &ide] {
            write_transcript(store, "dup", &[USER_LINE]);
        }
        write_transcript(&cli, "other", &[USER_LINE]);

        let found = discover_antigravity_sessions(&[cli.clone(), ide.clone()], 50);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].title, "new");
        assert_eq!(
            found[0].external_project_name.as_deref(),
            Some("antigravity")
        );

        let limited = discover_antigravity_sessions(&[cli, ide], 1);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].external_session_id, "dup");
    }

    #[test]
    fn find_transcript_rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("antigravity-cli");
        write_transcript(&store, "ok", &[USER_LINE]);
        let stores = vec![store];
        assert!(find_antigravity_transcript(&stores, "ok").is_some());
        assert!(find_antigravity_transcript(&stores, "../ok").is_none());
        assert!(find_antigravity_transcript(&stores, "..").is_none());
        assert!(find_antigravity_transcript(&stores, "missing").is_none());
    }

    #[test]
    fn meta_lookup_uses_the_store_that_holds_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("antigravity-cli");
        std::fs::create_dir_all(&store).unwrap();
        create_index(
            &store,
            &[(
                "c1",
                "Indexed",
                2,
                "2026-11-01 00:00:00+00:00",
                r#"["file:///w"]"#,
                "",
            )],
        );
        write_transcript(&store, "c1", &[USER_LINE]);
        let path = antigravity_transcript_path(&store, "c1");
        let meta = antigravity_meta_for(&[], &path, "c1");
        assert_eq!(meta.title.as_deref(), Some("Indexed"));
        assert_eq!(meta.working_dir.as_deref(), Some("/w"));
    }

    /// Real-store smoke check. Read-only: discovers and converts every
    /// top-level conversation in `$HOME/.gemini/antigravity-cli` without
    /// saving anything. Run with
    /// `cargo test -p rayucode-base --lib real_antigravity_store -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the developer's real Antigravity store"]
    fn real_antigravity_store_discovers_and_converts() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let store = PathBuf::from(home).join(".gemini/antigravity-cli");
        if !store.is_dir() {
            return;
        }
        let sessions = discover_antigravity_sessions(std::slice::from_ref(&store), 10_000);
        let mut messages = 0usize;
        for summary in &sessions {
            let session = crate::import::import_antigravity_session_from_path(
                Path::new(&summary.external_path),
                Some(&summary.external_session_id),
            )
            .unwrap_or_else(|err| panic!("{}: {err}", summary.external_session_id));
            assert_eq!(session.id, summary.imported_session_id);
            messages += session.messages.len();
        }
        eprintln!(
            "antigravity real store: {} sessions, {messages} messages",
            sessions.len()
        );
        assert!(!sessions.is_empty());
    }
}
