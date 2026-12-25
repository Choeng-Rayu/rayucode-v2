//! In-memory per-session file-exposure and nested-instruction delivery store.
//!
//! Replaces repeated `Session::load` disk reads in `agentgrep` while strictly
//! preserving delivered-range accuracy:
//! - Records only tool outputs actually delivered after context-guard and
//!   parallel-wave truncation (never errors, withheld outputs, or empty reads).
//! - Immediately invalidates affected paths when `edit`, `write`,
//!   `apply_patch`, `patch`, or `notebook_edit` mutates a file (via the
//!   `tool/file_changes.rs` chokepoint).
//! - Stores `(mtime, byte_len)` fingerprints so external/shell edits are
//!   detected on lookup.
//! - Resets cleanly on compaction, rewind, clear, and session close.
//! - Never stubs or blocks explicit `read` calls.

use crate::message::ContentBlock;
use crate::session::Session;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const MAX_ENTRIES_PER_SESSION: usize = 512;
const MAX_STORED_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_TRACKED_SESSIONS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub modified: Option<SystemTime>,
    pub byte_len: u64,
}

impl FileFingerprint {
    pub(crate) fn capture(path: &Path) -> Option<Self> {
        let Ok(meta) = std::fs::metadata(path) else {
            return None;
        };
        let modified = match meta.modified() {
            Ok(ts) => Some(ts),
            Err(err) => {
                crate::logging::debug(&format!(
                    "exposure_store mtime unavailable for {}: {err}",
                    path.display()
                ));
                None
            }
        };
        Some(Self {
            modified,
            byte_len: meta.len(),
        })
    }

    pub(crate) fn matches_disk(&self, path: &Path) -> bool {
        let Some(current) = Self::capture(path) else {
            return false;
        };
        current == *self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RecordedExposure {
    pub tool_name: String,
    pub input: Value,
    /// For `read` calls, the exact 1-based inclusive line range delivered.
    pub delivered_range: Option<(usize, usize)>,
    /// Compact output retained for `agentgrep` / `bash` exposure extraction.
    /// Empty for `read` calls (which only need `delivered_range`).
    pub compact_output: String,
    pub canonical_path: Option<PathBuf>,
    pub fingerprint: Option<FileFingerprint>,
    pub invalidated: bool,
    pub message_index: usize,
    pub timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionExposureSnapshot {
    pub entries: Vec<RecordedExposure>,
    pub total_messages: usize,
    pub compaction_cutoff: Option<usize>,
}

#[derive(Debug, Default)]
struct SessionExposureState {
    last_used: Option<std::time::Instant>,
    seeded: bool,
    entries: VecDeque<RecordedExposure>,
    total_messages: usize,
    compaction_cutoff: Option<usize>,
    compaction_generation: usize,
    delivered_nested_instructions: HashSet<PathBuf>,
    in_flight_nested_instructions: HashMap<PathBuf, std::time::Instant>,
    auto_init_checked: bool,
    #[cfg(test)]
    disk_seed_loads: usize,
}

type ExposureRegistry = Mutex<HashMap<String, SessionExposureState>>;

fn registry() -> &'static ExposureRegistry {
    static REGISTRY: OnceLock<ExposureRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn is_withheld_output(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("⚠️ OUTPUT WITHHELD:") || trimmed.starts_with("⚠️ CONTEXT LIMIT REACHED:")
}

fn is_context_guard_withheld(content: &str) -> bool {
    is_withheld_output(content)
}

/// Serialize a compact exposure payload for a `batch` subcall so the parent
/// agent records it ONLY after the outer batch passes context-overflow checks.
pub(crate) fn build_batch_subcall_exposure_meta(
    tool_name: &str,
    input: &Value,
    delivered_output: &str,
) -> Option<Value> {
    if is_withheld_output(delivered_output) || !matches!(tool_name, "read" | "agentgrep" | "bash") {
        return None;
    }
    if tool_name == "read" {
        let (start_line, end_line) =
            crate::tool::read::delivered_read_range_from_output(delivered_output)?;
        return Some(json!({
            "tool_name": "read",
            "input": compact_input_for_tool("read", input),
            "delivered_range": [start_line, end_line],
        }));
    }
    Some(json!({
        "tool_name": tool_name,
        "input": compact_input_for_tool(tool_name, input),
        "compact_output": crate::util::truncate_str(delivered_output, MAX_STORED_OUTPUT_BYTES),
    }))
}

/// Record deferred subcall exposures from a delivered (non-withheld) `batch`
/// tool output.
pub(crate) fn record_delivered_batch_exposures(
    session_id: &str,
    batch_output: &crate::tool::ToolOutput,
    working_dir: Option<&Path>,
    message_index: usize,
    compaction_generation: usize,
) {
    if session_id.trim().is_empty() || is_withheld_output(&batch_output.output) {
        return;
    }
    let Some(entries) = batch_output
        .metadata
        .as_ref()
        .and_then(|m| m.get("batch_subcall_exposures"))
        .and_then(Value::as_array)
    else {
        return;
    };
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let state = state_in_use(&mut map, session_id);
    if state.compaction_generation != compaction_generation {
        state.compaction_generation = compaction_generation;
        state.delivered_nested_instructions.clear();
        state.in_flight_nested_instructions.clear();
    }
    let now = Some(Utc::now());
    for item in entries {
        let Some(tool_name) = item.get("tool_name").and_then(Value::as_str) else {
            continue;
        };
        let input = item.get("input").cloned().unwrap_or(Value::Null);
        let entry = if tool_name == "read" {
            let Some(arr) = item.get("delivered_range").and_then(Value::as_array) else {
                continue;
            };
            let (Some(start), Some(end)) = (
                arr.first().and_then(Value::as_u64).map(|v| v as usize),
                arr.get(1).and_then(Value::as_u64).map(|v| v as usize),
            ) else {
                continue;
            };
            let Some(file_path) = input.get("file_path").and_then(Value::as_str) else {
                continue;
            };
            let canonical = canonical_or_resolved(file_path, working_dir);
            let fingerprint = FileFingerprint::capture(&canonical);
            RecordedExposure {
                tool_name: "read".to_string(),
                input,
                delivered_range: Some((start, end)),
                compact_output: String::new(),
                canonical_path: Some(canonical),
                fingerprint,
                invalidated: false,
                message_index,
                timestamp: now,
            }
        } else {
            let compact_output = item
                .get("compact_output")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            RecordedExposure {
                tool_name: tool_name.to_string(),
                input,
                delivered_range: None,
                compact_output,
                canonical_path: None,
                fingerprint: None,
                invalidated: false,
                message_index,
                timestamp: now,
            }
        };
        state.total_messages = state.total_messages.max(message_index.saturating_add(1));
        push_bounded(&mut state.entries, entry);
    }
}

fn canonical_or_resolved(raw_path: &str, working_dir: Option<&Path>) -> PathBuf {
    let p = Path::new(raw_path.trim().trim_matches('"').trim_matches('\''));
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(wd) = working_dir {
        wd.join(p)
    } else {
        p.to_path_buf()
    };
    std::fs::canonicalize(&resolved).unwrap_or(resolved)
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn compact_input_for_tool(tool_name: &str, input: &Value) -> Value {
    match tool_name {
        "read" => {
            let mut map = serde_json::Map::new();
            if let Some(fp) = input.get("file_path").and_then(Value::as_str) {
                map.insert("file_path".to_string(), json!(fp));
            }
            Value::Object(map)
        }
        "agentgrep" => {
            let mut map = serde_json::Map::new();
            for key in ["mode", "file", "query", "path"] {
                if let Some(v) = input.get(key).and_then(Value::as_str) {
                    map.insert(key.to_string(), json!(v));
                }
            }
            Value::Object(map)
        }
        "bash" => {
            let mut map = serde_json::Map::new();
            if let Some(cmd) = input.get("command").and_then(Value::as_str) {
                map.insert(
                    "command".to_string(),
                    json!(crate::util::truncate_str(cmd, 1024)),
                );
            }
            Value::Object(map)
        }
        _ => Value::Null,
    }
}

fn build_recorded_exposure(
    tool_name: &str,
    input: &Value,
    delivered_output: &str,
    is_error: bool,
    working_dir: Option<&Path>,
    message_index: usize,
    timestamp: Option<DateTime<Utc>>,
) -> Option<RecordedExposure> {
    if is_error || is_context_guard_withheld(delivered_output) {
        return None;
    }
    if !matches!(tool_name, "read" | "agentgrep" | "bash") {
        return None;
    }

    if tool_name == "read" {
        let range = crate::tool::read::delivered_read_range_from_output(delivered_output)?;
        let file_path = input.get("file_path").and_then(Value::as_str)?;
        let canonical = canonical_or_resolved(file_path, working_dir);
        let fingerprint = FileFingerprint::capture(&canonical);
        return Some(RecordedExposure {
            tool_name: "read".to_string(),
            input: compact_input_for_tool("read", input),
            delivered_range: Some(range),
            compact_output: String::new(),
            canonical_path: Some(canonical),
            fingerprint,
            invalidated: false,
            message_index,
            timestamp,
        });
    }

    let compact_output =
        crate::util::truncate_str(delivered_output, MAX_STORED_OUTPUT_BYTES).to_string();
    Some(RecordedExposure {
        tool_name: tool_name.to_string(),
        input: compact_input_for_tool(tool_name, input),
        delivered_range: None,
        compact_output,
        canonical_path: None,
        fingerprint: None,
        invalidated: false,
        message_index,
        timestamp,
    })
}

fn push_bounded(entries: &mut VecDeque<RecordedExposure>, entry: RecordedExposure) {
    if entries.len() >= MAX_ENTRIES_PER_SESSION {
        entries.pop_front();
    }
    entries.push_back(entry);
}

/// The state of a session that is used right now. When too many are tracked,
/// the one unused for the longest time is forgotten, never one still at work.
fn state_in_use<'a>(
    map: &'a mut HashMap<String, SessionExposureState>,
    session_id: &str,
) -> &'a mut SessionExposureState {
    if map.len() >= MAX_TRACKED_SESSIONS && !map.contains_key(session_id) {
        let oldest = map
            .iter()
            .min_by_key(|(_, state)| state.last_used)
            .map(|(id, _)| id.clone());
        if let Some(oldest) = oldest {
            map.remove(&oldest);
        }
    }
    let state = map.entry(session_id.to_string()).or_default();
    state.last_used = Some(std::time::Instant::now());
    state
}

/// Mark a brand-new empty session as already seeded so `agentgrep` never hits
/// disk to load an empty session transcript.
pub(crate) fn mark_fresh_session(session_id: &str) {
    if session_id.trim().is_empty() {
        return;
    }
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let state = state_in_use(&mut map, session_id);
    state.seeded = true;
    state.entries.clear();
    state.total_messages = 0;
    state.compaction_cutoff = None;
    state.compaction_generation = 0;
    state.delivered_nested_instructions.clear();
    state.in_flight_nested_instructions.clear();
    state.auto_init_checked = false;
}

/// Record a delivered tool result strictly after context-guard and wave-budget
/// truncation.
#[expect(
    clippy::too_many_arguments,
    reason = "tool delivery recording needs session id, tool metadata, final delivered output, error flag, working dir, transcript index, and compaction generation"
)]
pub(crate) fn record_delivered_tool_output(
    session_id: &str,
    tool_name: &str,
    input: &Value,
    delivered_output: &str,
    is_error: bool,
    working_dir: Option<&Path>,
    message_index: usize,
    compaction_generation: usize,
) {
    if session_id.trim().is_empty() {
        return;
    }
    let Some(entry) = build_recorded_exposure(
        tool_name,
        input,
        delivered_output,
        is_error,
        working_dir,
        message_index,
        Some(Utc::now()),
    ) else {
        return;
    };

    let Ok(mut map) = registry().lock() else {
        return;
    };
    let state = state_in_use(&mut map, session_id);
    if state.compaction_generation != compaction_generation {
        state.compaction_generation = compaction_generation;
        state.delivered_nested_instructions.clear();
        state.in_flight_nested_instructions.clear();
    }
    state.total_messages = state.total_messages.max(message_index.saturating_add(1));
    push_bounded(&mut state.entries, entry);
}

/// Immediately invalidate cached read exposures for `path` when any editing
/// tool mutates it.
pub(crate) fn invalidate_path(session_id: &str, path: &Path) {
    if session_id.trim().is_empty() {
        return;
    }
    let target = canonicalize_best_effort(path);
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let Some(state) = map.get_mut(session_id) else {
        return;
    };
    for entry in &mut state.entries {
        if let Some(ref entry_path) = entry.canonical_path
            && (entry_path == &target || entry_path == path)
        {
            entry.invalidated = true;
        }
    }
}

/// Update compaction cutoff and generation, clearing delivered nested
/// instruction tracking so nested rules re-attach cleanly after compaction.
pub(crate) fn advance_compaction(
    session_id: &str,
    covers_up_to_turn: usize,
    compaction_generation: usize,
) {
    if session_id.trim().is_empty() {
        return;
    }
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let state = state_in_use(&mut map, session_id);
    state.compaction_cutoff = Some(covers_up_to_turn);
    if state.compaction_generation != compaction_generation {
        state.compaction_generation = compaction_generation;
        state.delivered_nested_instructions.clear();
        state.in_flight_nested_instructions.clear();
    }
}

/// Reset in-memory entries after rewind/undo-rewind so the next lookup lazily
/// re-seeds once from the rewound persisted transcript.
pub(crate) fn reset_for_rewind(session_id: &str) {
    if session_id.trim().is_empty() {
        return;
    }
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let state = state_in_use(&mut map, session_id);
    state.seeded = false;
    state.entries.clear();
    state.total_messages = 0;
    state.compaction_cutoff = None;
    state.delivered_nested_instructions.clear();
    state.in_flight_nested_instructions.clear();
}

/// Evict all cached exposure state for a closed/cleared session.
pub(crate) fn evict_session(session_id: &str) {
    if let Ok(mut map) = registry().lock() {
        map.remove(session_id);
    }
}

pub(crate) fn current_compaction_generation(session_id: &str) -> usize {
    match registry().lock() {
        Ok(map) => map.get(session_id).map_or(0, |s| s.compaction_generation),
        Err(_) => 0,
    }
}

/// Claim the once-per-session automatic `RAYU.md` initialization check after
/// verifying an eligible workspace source edit. Returns `true` the first time.
pub(crate) fn claim_auto_init_check(session_id: &str) -> bool {
    if session_id.trim().is_empty() {
        return false;
    }
    let Ok(mut map) = registry().lock() else {
        return false;
    };
    let state = state_in_use(&mut map, session_id);
    if state.auto_init_checked {
        return false;
    }
    state.auto_init_checked = true;
    true
}

/// TTL for an unsettled in-flight nested-instruction claim (handles cancelled
/// or errored reads that never reach `settle_nested_instructions`).
const IN_FLIGHT_NESTED_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Atomically claim a nested instruction file for attachment during the
/// current compaction generation. Returns `true` only for the first concurrent
/// reader in a parallel wave/batch so sibling reads do not duplicate it.
pub(crate) fn try_claim_nested_instruction(
    session_id: &str,
    canonical_path: &Path,
    compaction_generation: usize,
) -> bool {
    if session_id.trim().is_empty() {
        return true;
    }
    let Ok(mut map) = registry().lock() else {
        return true;
    };
    let state = state_in_use(&mut map, session_id);
    if state.compaction_generation != compaction_generation {
        state.compaction_generation = compaction_generation;
        state.delivered_nested_instructions.clear();
        state.in_flight_nested_instructions.clear();
    }
    if state.delivered_nested_instructions.contains(canonical_path) {
        return false;
    }
    state
        .in_flight_nested_instructions
        .retain(|_, claimed_at| claimed_at.elapsed() < IN_FLIGHT_NESTED_TTL);
    if state
        .in_flight_nested_instructions
        .contains_key(canonical_path)
    {
        return false;
    }
    state
        .in_flight_nested_instructions
        .insert(canonical_path.to_path_buf(), std::time::Instant::now());
    true
}

/// Settle previously claimed nested instructions after truncation checks:
/// promote confirmed blocks to `delivered`, and release dropped claims so the
/// next read in that subdirectory can attach them cleanly.
pub(crate) fn settle_nested_instructions(
    session_id: &str,
    delivered: &[PathBuf],
    dropped: &[PathBuf],
    compaction_generation: usize,
) {
    if session_id.trim().is_empty() || (delivered.is_empty() && dropped.is_empty()) {
        return;
    }
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let state = state_in_use(&mut map, session_id);
    if state.compaction_generation != compaction_generation {
        state.compaction_generation = compaction_generation;
        state.delivered_nested_instructions.clear();
        state.in_flight_nested_instructions.clear();
    }
    for path in dropped {
        state.in_flight_nested_instructions.remove(path);
    }
    for path in delivered {
        state.in_flight_nested_instructions.remove(path);
        state.delivered_nested_instructions.insert(path.clone());
    }
}

/// Release any unsettled in-flight nested-instruction claims for `session_id`
/// (called after a parallel wave finishes or when a read/batch errors or is
/// interrupted so no claim lingers for the TTL window).
pub(crate) fn release_in_flight_nested_instructions(session_id: &str) {
    if session_id.trim().is_empty() {
        return;
    }
    if let Ok(mut map) = registry().lock()
        && let Some(state) = map.get_mut(session_id)
    {
        state.in_flight_nested_instructions.clear();
    }
}

/// Whether a nested instruction file (canonical path) was already delivered
/// during the current compaction generation.
#[cfg(test)]
pub(crate) fn is_nested_instruction_delivered(
    session_id: &str,
    canonical_path: &Path,
    compaction_generation: usize,
) -> bool {
    let Ok(map) = registry().lock() else {
        return false;
    };
    let Some(state) = map.get(session_id) else {
        return false;
    };
    state.compaction_generation == compaction_generation
        && state.delivered_nested_instructions.contains(canonical_path)
}

/// Mark nested instruction files (canonical paths) as delivered only after
/// verifying their blocks survived truncation.
#[cfg(test)]
pub(crate) fn mark_nested_instructions_delivered(
    session_id: &str,
    canonical_paths: &[PathBuf],
    compaction_generation: usize,
) {
    settle_nested_instructions(session_id, canonical_paths, &[], compaction_generation);
}

/// Return current in-memory exposure snapshot for `agentgrep`.
///
/// If the session has never been seeded in this daemon process (for example
/// after a restart/resume), calls `seed_loader` at most once outside the lock
/// to populate prior transcript exposures, then serves all subsequent searches
/// purely from memory.
pub(crate) fn snapshot_for_agentgrep<F>(
    session_id: &str,
    working_dir: Option<&Path>,
    seed_loader: F,
) -> SessionExposureSnapshot
where
    F: FnOnce() -> Option<Session>,
{
    let needs_seed = {
        let Ok(map) = registry().lock() else {
            return SessionExposureSnapshot::default();
        };
        map.get(session_id).map(|s| !s.seeded).unwrap_or(true)
    };

    if needs_seed {
        let loaded_session = seed_loader();
        let seeded_entries = loaded_session
            .as_ref()
            .map(|session| extract_exposures_from_session(session, working_dir));

        if let Ok(mut map) = registry().lock() {
            let state = state_in_use(&mut map, session_id);
            if !state.seeded {
                #[cfg(test)]
                {
                    state.disk_seed_loads += 1;
                }
                if let Some((entries, total_messages, cutoff, seeded_gen)) = seeded_entries {
                    let live_existing: Vec<RecordedExposure> = state.entries.drain(..).collect();
                    let min_live_index = live_existing
                        .iter()
                        .map(|e| e.message_index)
                        .min()
                        .unwrap_or(usize::MAX);
                    for entry in entries {
                        if entry.message_index < min_live_index {
                            push_bounded(&mut state.entries, entry);
                        }
                    }
                    for entry in live_existing {
                        push_bounded(&mut state.entries, entry);
                    }
                    state.total_messages = state.total_messages.max(total_messages);
                    if state.compaction_cutoff.is_none() {
                        state.compaction_cutoff = cutoff;
                    }
                    state.compaction_generation = state.compaction_generation.max(seeded_gen);
                }
                state.seeded = true;
            }
        }
    }

    let Ok(map) = registry().lock() else {
        return SessionExposureSnapshot::default();
    };
    let Some(state) = map.get(session_id) else {
        return SessionExposureSnapshot::default();
    };
    SessionExposureSnapshot {
        entries: state
            .entries
            .iter()
            .filter(|e| !e.invalidated)
            .cloned()
            .collect(),
        total_messages: state.total_messages.max(1),
        compaction_cutoff: state.compaction_cutoff,
    }
}

fn extract_exposures_from_session(
    session: &Session,
    working_dir: Option<&Path>,
) -> (Vec<RecordedExposure>, usize, Option<usize>, usize) {
    let effective_wd = working_dir.or_else(|| session.working_dir.as_deref().map(Path::new));
    let total_messages = session.messages.len().max(1);
    let cutoff = session
        .compaction
        .as_ref()
        .map(|state| crate::compaction::summarized_messages(state).min(total_messages));
    let generation = session
        .compaction
        .as_ref()
        .map(|state| state.compacted_count)
        .unwrap_or(0);

    let mut calls: HashMap<&str, (&str, &Value)> = HashMap::new();
    let mut out = Vec::new();
    for (message_index, message) in session.messages.iter().enumerate() {
        for block in &message.content {
            match block {
                ContentBlock::ToolUse {
                    id, name, input, ..
                } => {
                    calls.insert(id.as_str(), (name.as_str(), input));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    let Some((name, input)) = calls.remove(tool_use_id.as_str()) else {
                        continue;
                    };
                    if let Some(entry) = build_recorded_exposure(
                        name,
                        input,
                        content,
                        *is_error == Some(true),
                        effective_wd,
                        message_index,
                        message.timestamp,
                    ) {
                        out.push(entry);
                    }
                }
                _ => {}
            }
        }
    }
    (out, total_messages, cutoff, generation)
}

#[cfg(test)]
pub(crate) fn disk_seed_loads_for_session(session_id: &str) -> usize {
    registry()
        .lock()
        .ok()
        .and_then(|map| map.get(session_id).map(|s| s.disk_seed_loads))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Role;

    #[test]
    fn live_session_never_reloads_from_disk_and_invalidates_on_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.rs");
        std::fs::write(&file, "fn a() {}\nfn b() {}\n").unwrap();
        let sid = format!("test-exposure-live-{}", uuid::Uuid::new_v4());

        mark_fresh_session(&sid);
        record_delivered_tool_output(
            &sid,
            "read",
            &json!({"file_path": "demo.rs"}),
            "    1\tfn a() {}\n    2\tfn b() {}\n",
            false,
            Some(dir.path()),
            2,
            0,
        );

        let snap = snapshot_for_agentgrep(&sid, Some(dir.path()), || {
            panic!("fresh live session must not hit disk seed loader");
        });
        assert_eq!(disk_seed_loads_for_session(&sid), 0);
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].delivered_range, Some((1, 2)));

        invalidate_path(&sid, &file);
        let snap_after = snapshot_for_agentgrep(&sid, Some(dir.path()), || {
            panic!("still seeded in memory");
        });
        assert!(snap_after.entries.is_empty());

        evict_session(&sid);
    }

    #[test]
    fn a_full_store_forgets_the_session_unused_for_the_longest_time() {
        let mut map = HashMap::new();
        for index in 0..MAX_TRACKED_SESSIONS {
            state_in_use(&mut map, &format!("session-{index}")).total_messages = 1;
        }
        state_in_use(&mut map, "session-0");
        for index in 0..10 {
            state_in_use(&mut map, &format!("newer-{index}"));
            assert_eq!(state_in_use(&mut map, "session-0").total_messages, 1);
        }
        assert_eq!(map.len(), MAX_TRACKED_SESSIONS);
        assert!(!map.contains_key("session-1") && !map.contains_key("session-10"));
        assert!(map.contains_key("session-11"));
    }

    /// Older versions saved only the last batch of a repeated compaction, so
    /// files from the earlier batches looked as if the AI still knew them.
    #[test]
    fn everything_summarized_counts_as_out_of_context() {
        let mut session = Session::create(None, None);
        for turn in 0..10 {
            session.add_message(
                Role::User,
                vec![ContentBlock::Text {
                    text: format!("turn {turn}"),
                    cache_control: None,
                }],
            );
        }
        session.compaction = Some(crate::session::StoredCompactionState {
            summary_text: "two batches: 5 and 3 messages".into(),
            openai_encrypted_content: None,
            covers_up_to_turn: 3,
            original_turn_count: 3,
            compacted_count: 8,
        });
        let (_, total, cutoff, generation) = extract_exposures_from_session(&session, None);
        assert_eq!((total, cutoff, generation), (10, Some(8), 8));
    }

    #[test]
    fn skips_errored_withheld_and_empty_reads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("demo.rs");
        std::fs::write(&file, "fn a() {}\n").unwrap();
        let sid = format!("test-exposure-filter-{}", uuid::Uuid::new_v4());

        mark_fresh_session(&sid);
        record_delivered_tool_output(
            &sid,
            "read",
            &json!({"file_path": "demo.rs"}),
            "    1\tfn a() {}\n",
            true,
            Some(dir.path()),
            1,
            0,
        );
        record_delivered_tool_output(
            &sid,
            "read",
            &json!({"file_path": "demo.rs"}),
            "⚠️ OUTPUT WITHHELD: too large",
            false,
            Some(dir.path()),
            2,
            0,
        );
        record_delivered_tool_output(
            &sid,
            "read",
            &json!({"file_path": "demo.rs"}),
            "(empty file)",
            false,
            Some(dir.path()),
            3,
            0,
        );

        let snap = snapshot_for_agentgrep(&sid, Some(dir.path()), || None);
        assert!(snap.entries.is_empty());
        evict_session(&sid);
    }

    #[test]
    fn resumed_session_seeds_from_disk_at_most_once_and_compaction_resets_nested() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mod.rs");
        std::fs::write(&file, "pub fn ok() {}\n").unwrap();
        let sid = format!("test-exposure-resume-{}", uuid::Uuid::new_v4());

        let mut session = Session::create(None, None);
        session.id = sid.clone();
        session.working_dir = Some(dir.path().display().to_string());
        session.add_message(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "read".to_string(),
                input: json!({"file_path": "mod.rs"}),
                thought_signature: None,
            }],
        );
        session.add_message(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".to_string(),
                content: "    1\tpub fn ok() {}\n".to_string(),
                is_error: Some(false),
            }],
        );

        let mut loader_calls = 0usize;
        let first = snapshot_for_agentgrep(&sid, Some(dir.path()), || {
            loader_calls += 1;
            Some(session.clone())
        });
        assert_eq!(loader_calls, 1);
        assert_eq!(disk_seed_loads_for_session(&sid), 1);
        assert_eq!(first.entries.len(), 1);

        let second = snapshot_for_agentgrep(&sid, Some(dir.path()), || {
            loader_calls += 1;
            Some(session.clone())
        });
        assert_eq!(loader_calls, 1, "second lookup must not reload from disk");
        assert_eq!(second.entries.len(), 1);

        let nested = dir.path().join("sub/AGENTS.md");
        mark_nested_instructions_delivered(&sid, std::slice::from_ref(&nested), 0);
        assert!(is_nested_instruction_delivered(&sid, &nested, 0));

        advance_compaction(&sid, 2, 1);
        assert!(
            !is_nested_instruction_delivered(&sid, &nested, 1),
            "compaction must reset delivered nested instructions"
        );

        evict_session(&sid);
    }
}
