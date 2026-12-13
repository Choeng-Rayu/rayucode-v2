//! Parser for Google Antigravity (`agy`) conversation transcripts.
//!
//! Antigravity keeps one folder per conversation under `<store>/brain/<id>/`,
//! where `<store>` is `~/.gemini/antigravity-cli` (CLI) or one of the IDE
//! stores (`~/.gemini/antigravity`, ...). The full JSON transcript lives at
//! `brain/<id>/.system_generated/logs/transcript_full.jsonl`. The sibling
//! `transcript.jsonl` truncates long fields, so it is never read here.
//!
//! Each line is one "step":
//!
//! ```json
//! {"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE",
//!  "created_at":"2026-11-23T09:14:34Z","model":"...","content":"...",
//!  "tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}
//! ```
//!
//! Observed on real data:
//! - Tool outputs are separate `MODEL` steps (`GENERIC`, `VIEW_FILE`,
//!   `RUN_COMMAND`, ...) that follow the `PLANNER_RESPONSE` holding the calls,
//!   one output per call, in call order. Tool calls carry no ids.
//! - Lines are sometimes written out of order (an output before its planner
//!   step), so steps are ordered by `step_index`, which is unique per file.
//! - An interrupted turn can leave calls without outputs.
//! - User input wraps the prompt in `<USER_REQUEST>` and appends
//!   `<ADDITIONAL_METADATA>` / `<USER_SETTINGS_CHANGE>` blocks.
//! - Some tool args are JSON-encoded twice (`"\"ls\""`).
//! - A line can be malformed (partially written); it is skipped.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::{
    ExternalMessageRecord, ExternalSessionRecord, ImportCoreResult, file_modified_datetime,
    truncate_str, truncate_title_text,
};

/// Canonical source id for Antigravity sessions.
pub const ANTIGRAVITY_SOURCE: &str = "antigravity";

/// Transcript path relative to a conversation's `brain/<id>/` folder.
pub const ANTIGRAVITY_TRANSCRIPT_RELATIVE_PATH: &str =
    ".system_generated/logs/transcript_full.jsonl";

/// Store folders (relative to the user's home) that may hold Antigravity data.
/// The CLI store is listed first so it wins when the same id appears twice.
pub const ANTIGRAVITY_STORE_RELATIVE_DIRS: &[&str] = &[
    ".gemini/antigravity-cli",
    ".gemini/antigravity",
    ".gemini/antigravity-ide",
];

/// Placeholder result for a tool call whose output was never recorded.
pub const ANTIGRAVITY_INTERRUPTED_TOOL_OUTPUT: &str =
    "Tool call was interrupted before Antigravity recorded any output.";

const ERROR_NOTE_MAX_BYTES: usize = 2_000;

#[derive(Debug, Deserialize)]
struct RawStep {
    #[serde(default)]
    step_index: i64,
    #[serde(default)]
    source: String,
    #[serde(default, rename = "type")]
    step_type: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<RawToolCall>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    exit_code: Option<i64>,
    #[serde(default)]
    media: Vec<RawMedia>,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct RawMedia {
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    uri: Option<String>,
}

/// One normalized transcript event, in conversation order.
#[derive(Debug, Clone, PartialEq)]
pub enum AntigravityEvent {
    User {
        text: String,
        timestamp: Option<DateTime<Utc>>,
    },
    Assistant {
        text: String,
        timestamp: Option<DateTime<Utc>>,
    },
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
        timestamp: Option<DateTime<Utc>>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
        timestamp: Option<DateTime<Utc>>,
    },
}

/// A parsed Antigravity transcript.
#[derive(Debug, Clone, Default)]
pub struct AntigravityTranscript {
    pub events: Vec<AntigravityEvent>,
    /// First model id reported by a planner step.
    pub model: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl AntigravityTranscript {
    /// First user prompt, used as a fallback title.
    pub fn first_user_text(&self) -> Option<&str> {
        self.events.iter().find_map(|event| match event {
            AntigravityEvent::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn has_conversation(&self) -> bool {
        self.events.iter().any(|event| {
            matches!(
                event,
                AntigravityEvent::User { .. } | AntigravityEvent::Assistant { .. }
            )
        })
    }
}

fn parse_timestamp(value: Option<&str>) -> Option<DateTime<Utc>> {
    value
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// Keep only the user's own words from an Antigravity `USER_INPUT` step.
///
/// The prompt is wrapped in `<USER_REQUEST>...</USER_REQUEST>` and followed by
/// injected context blocks (local time, slash-command expansions, settings
/// changes). Input without the wrapper is returned trimmed.
pub fn strip_antigravity_user_wrappers(content: &str) -> String {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    if let Some(start) = content.find(OPEN) {
        let rest = &content[start + OPEN.len()..];
        let inner = match rest.find(CLOSE) {
            Some(end) => &rest[..end],
            None => rest,
        };
        return inner.trim().to_string();
    }
    content.trim().to_string()
}

/// Undo the double JSON encoding Antigravity applies to some tool args.
///
/// A string value that is itself a JSON string literal (`"\"ls -la\""`) is
/// decoded once. Every other value is returned unchanged.
pub fn normalize_antigravity_tool_args(args: &serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(map) = args else {
        return if args.is_null() {
            serde_json::Value::Object(Default::default())
        } else {
            args.clone()
        };
    };
    let normalized = map
        .iter()
        .map(|(key, value)| {
            let value = match value {
                serde_json::Value::String(raw)
                    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') =>
                {
                    match serde_json::from_str::<String>(raw) {
                        Ok(decoded) => serde_json::Value::String(decoded),
                        Err(_) => value.clone(),
                    }
                }
                _ => value.clone(),
            };
            (key.clone(), value)
        })
        .collect();
    serde_json::Value::Object(normalized)
}

/// Convert a `file://` URI to a local path string, percent-decoding it.
/// Returns `None` for other schemes or empty paths.
pub fn antigravity_file_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    // `file://host/path` is not produced by Antigravity; only accept an
    // absolute path (Unix `/...` or Windows `/C:/...`).
    if !rest.starts_with('/') {
        return None;
    }
    let decoded = percent_decode(rest)?;
    let bytes = decoded.as_bytes();
    let path = if bytes.len() >= 3 && bytes[2] == b':' && bytes[1].is_ascii_alphabetic() {
        decoded[1..].to_string()
    } else {
        decoded
    };
    (!path.is_empty()).then_some(path)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Conversation id for a `brain/<id>/.system_generated/logs/transcript_full.jsonl` path.
pub fn antigravity_session_id_from_path(path: &Path) -> Option<String> {
    let conversation_dir = path.parent()?.parent()?.parent()?;
    let id = conversation_dir.file_name()?.to_str()?.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// Transcript path for conversation `id` inside an Antigravity store folder.
pub fn antigravity_transcript_path(store_dir: &Path, id: &str) -> PathBuf {
    store_dir
        .join("brain")
        .join(id)
        .join(ANTIGRAVITY_TRANSCRIPT_RELATIVE_PATH)
}

pub fn imported_antigravity_session_id(session_id: &str) -> String {
    format!("imported_antigravity_{}", session_id)
}

fn media_lines(media: &[RawMedia]) -> Vec<String> {
    media
        .iter()
        .filter_map(|item| {
            let uri = item.uri.as_deref()?.trim();
            if uri.is_empty() {
                return None;
            }
            let location = antigravity_file_uri_to_path(uri).unwrap_or_else(|| uri.to_string());
            let kind = item.mime_type.as_deref().unwrap_or("media");
            Some(format!("[{kind}: {location}]"))
        })
        .collect()
}

fn join_nonempty(parts: impl IntoIterator<Item = String>) -> String {
    parts
        .into_iter()
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_output(step: &RawStep) -> (String, bool) {
    let mut parts = Vec::new();
    let content = step.content.clone().unwrap_or_default();
    parts.push(content.clone());
    let mut is_error = false;
    if let Some(error) = step
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        is_error = true;
        if !content.contains(error) {
            parts.push(format!("Error: {error}"));
        }
    }
    if let Some(code) = step.exit_code
        && code != 0
    {
        is_error = true;
        parts.push(format!("Exit code: {code}"));
    }
    parts.extend(media_lines(&step.media));
    (join_nonempty(parts), is_error)
}

/// Parse an Antigravity `transcript_full.jsonl` file.
pub fn parse_antigravity_transcript(path: &Path) -> std::io::Result<AntigravityTranscript> {
    let file = File::open(path)?;
    let mut steps: Vec<RawStep> = Vec::new();
    // Split on raw bytes so one non-UTF-8 or half-written line (Antigravity
    // may still be appending) is skipped instead of failing the whole file.
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(step) = serde_json::from_str::<RawStep>(trimmed) {
            steps.push(step);
        }
    }
    // Stable sort: file order breaks ties if an index ever repeats.
    steps.sort_by_key(|step| step.step_index);
    Ok(build_transcript(&steps))
}

fn build_transcript(steps: &[RawStep]) -> AntigravityTranscript {
    let mut transcript = AntigravityTranscript::default();
    // Calls from the latest planner step still waiting for their output.
    let mut pending: std::collections::VecDeque<String> = Default::default();

    fn close_pending(
        pending: &mut std::collections::VecDeque<String>,
        events: &mut Vec<AntigravityEvent>,
        timestamp: Option<DateTime<Utc>>,
    ) {
        while let Some(tool_use_id) = pending.pop_front() {
            events.push(AntigravityEvent::ToolResult {
                tool_use_id,
                content: ANTIGRAVITY_INTERRUPTED_TOOL_OUTPUT.to_string(),
                is_error: true,
                timestamp,
            });
        }
    }

    for step in steps {
        let timestamp = parse_timestamp(step.created_at.as_deref());
        if let Some(ts) = timestamp {
            transcript.created_at = Some(transcript.created_at.map_or(ts, |c| c.min(ts)));
            transcript.updated_at = Some(transcript.updated_at.map_or(ts, |u| u.max(ts)));
        }
        match (step.source.as_str(), step.step_type.as_str()) {
            (_, "USER_INPUT") => {
                close_pending(&mut pending, &mut transcript.events, timestamp);
                let mut parts = vec![strip_antigravity_user_wrappers(
                    step.content.as_deref().unwrap_or_default(),
                )];
                parts.extend(media_lines(&step.media));
                let text = join_nonempty(parts);
                if !text.is_empty() {
                    transcript
                        .events
                        .push(AntigravityEvent::User { text, timestamp });
                }
            }
            (_, "PLANNER_RESPONSE") => {
                close_pending(&mut pending, &mut transcript.events, timestamp);
                if transcript.model.is_none() {
                    transcript.model = step
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                        .map(str::to_string);
                }
                if let Some(text) = step.content.as_deref().map(str::trim)
                    && !text.is_empty()
                {
                    transcript.events.push(AntigravityEvent::Assistant {
                        text: text.to_string(),
                        timestamp,
                    });
                }
                for (n, call) in step.tool_calls.iter().enumerate() {
                    let name = call.name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let id = format!("ag_{}_{}", step.step_index, n);
                    transcript.events.push(AntigravityEvent::ToolCall {
                        id: id.clone(),
                        name: name.to_string(),
                        input: normalize_antigravity_tool_args(&call.args),
                        timestamp,
                    });
                    pending.push_back(id);
                }
            }
            ("SYSTEM", "ERROR_MESSAGE") => {
                let text = step
                    .error
                    .as_deref()
                    .or(step.content.as_deref())
                    .map(str::trim)
                    .unwrap_or_default();
                if !text.is_empty() {
                    transcript.events.push(AntigravityEvent::Assistant {
                        text: format!(
                            "[Antigravity error] {}",
                            truncate_str(text, ERROR_NOTE_MAX_BYTES)
                        ),
                        timestamp,
                    });
                }
            }
            ("MODEL", _) => {
                let (content, is_error) = tool_output(step);
                if let Some(tool_use_id) = pending.pop_front() {
                    transcript.events.push(AntigravityEvent::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                        timestamp,
                    });
                } else if let Some(AntigravityEvent::ToolResult {
                    content: last,
                    is_error: last_error,
                    ..
                }) = transcript.events.last_mut()
                {
                    // More outputs than calls: keep the text on the last result.
                    if !content.is_empty() {
                        last.push_str("\n\n");
                        last.push_str(&content);
                    }
                    *last_error |= is_error;
                }
            }
            // SYSTEM_MESSAGE, CHECKPOINT, CONVERSATION_HISTORY and other
            // system bookkeeping are injected context, not conversation.
            _ => {}
        }
    }
    close_pending(&mut pending, &mut transcript.events, transcript.updated_at);
    transcript
}

/// Metadata Antigravity keeps outside the transcript (its summaries index).
#[derive(Debug, Clone, Default)]
pub struct AntigravityConversationMeta {
    pub title: Option<String>,
    pub working_dir: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Fallback title when neither the index nor the transcript has one.
pub fn antigravity_default_title(session_id: &str) -> String {
    format!("Antigravity session {}", truncate_str(session_id, 8))
}

/// Load an Antigravity transcript as a flat [`ExternalSessionRecord`].
///
/// `meta` carries index metadata (title, workspace) when the caller has it.
/// Tool calls and outputs are included only when `include_tools` is set.
pub fn load_antigravity_external_session(
    path: &Path,
    include_tools: bool,
    meta: Option<&AntigravityConversationMeta>,
) -> ImportCoreResult<Option<ExternalSessionRecord>> {
    let Some(session_id) = antigravity_session_id_from_path(path) else {
        return Ok(None);
    };
    let transcript = parse_antigravity_transcript(path)?;
    if !transcript.has_conversation() {
        return Ok(None);
    }
    let mut messages = Vec::new();
    for event in &transcript.events {
        let (role, text, timestamp) = match event {
            AntigravityEvent::User { text, timestamp } => ("user", text.clone(), *timestamp),
            AntigravityEvent::Assistant { text, timestamp } => {
                ("assistant", text.clone(), *timestamp)
            }
            AntigravityEvent::ToolCall {
                name,
                input,
                timestamp,
                ..
            } if include_tools => (
                "assistant",
                format!(
                    "[tool call: {name}] {}",
                    serde_json::to_string(input).unwrap_or_default()
                ),
                *timestamp,
            ),
            AntigravityEvent::ToolResult {
                content, timestamp, ..
            } if include_tools => ("assistant", format!("[tool result] {content}"), *timestamp),
            _ => continue,
        };
        if text.trim().is_empty() {
            continue;
        }
        messages.push(ExternalMessageRecord {
            role: role.to_string(),
            text,
            timestamp,
            id: None,
        });
    }
    if messages.is_empty() {
        return Ok(None);
    }
    let file_time = file_modified_datetime(path);
    let updated_at = meta
        .and_then(|m| m.updated_at)
        .or(transcript.updated_at)
        .or(file_time)
        .unwrap_or_else(Utc::now);
    let created_at = transcript.created_at.unwrap_or(updated_at);
    let title = meta
        .and_then(|m| m.title.clone())
        .or_else(|| {
            transcript
                .first_user_text()
                .map(|text| truncate_title_text(text, 72))
        })
        .unwrap_or_else(|| antigravity_default_title(&session_id));
    Ok(Some(ExternalSessionRecord {
        source: ANTIGRAVITY_SOURCE,
        short_name: Some(format!("antigravity {}", truncate_str(&session_id, 8))),
        title: Some(title),
        working_dir: meta.and_then(|m| m.working_dir.clone()),
        provider_key: Some(ANTIGRAVITY_SOURCE.to_string()),
        model: transcript.model.clone(),
        created_at,
        updated_at,
        path: path.to_path_buf(),
        messages,
        session_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_transcript(dir: &Path, id: &str, lines: &[&str]) -> PathBuf {
        let path = antigravity_transcript_path(dir, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(&path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        path
    }

    const USER: &str = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T09:14:30Z","content":"<USER_REQUEST>\nfix the bug\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-23T16:14:30+07:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nmodel changed\n</USER_SETTINGS_CHANGE>"}"#;

    #[test]
    fn strips_user_request_wrapper_and_metadata() {
        assert_eq!(
            strip_antigravity_user_wrappers(
                "<USER_REQUEST>\n hi there \n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"
            ),
            "hi there"
        );
        assert_eq!(strip_antigravity_user_wrappers("  plain  "), "plain");
        assert_eq!(
            strip_antigravity_user_wrappers("<USER_REQUEST>\nunterminated"),
            "unterminated"
        );
    }

    #[test]
    fn decodes_double_encoded_args_only() {
        let args = serde_json::json!({
            "CommandLine": "\"ls -la\"",
            "Path": "/tmp/a",
            "Quoted": "\"not json",
            "Lines": 5,
        });
        let out = normalize_antigravity_tool_args(&args);
        assert_eq!(out["CommandLine"], "ls -la");
        assert_eq!(out["Path"], "/tmp/a");
        assert_eq!(out["Quoted"], "\"not json");
        assert_eq!(out["Lines"], 5);
        assert_eq!(
            normalize_antigravity_tool_args(&serde_json::Value::Null),
            serde_json::json!({})
        );
    }

    #[test]
    fn file_uri_to_path_decodes_and_rejects_other_schemes() {
        assert_eq!(
            antigravity_file_uri_to_path("file:///home/u/my%20repo"),
            Some("/home/u/my repo".to_string())
        );
        assert_eq!(
            antigravity_file_uri_to_path("file:///C:/Users/u/repo"),
            Some("C:/Users/u/repo".to_string())
        );
        assert_eq!(antigravity_file_uri_to_path("https://x/y"), None);
        assert_eq!(antigravity_file_uri_to_path("file://host/share"), None);
        assert_eq!(
            antigravity_file_uri_to_path("file:///a/100%"),
            Some("/a/100%".to_string())
        );
    }

    #[test]
    fn session_id_comes_from_brain_folder() {
        let path = antigravity_transcript_path(Path::new("/s"), "abc-123");
        assert_eq!(
            antigravity_session_id_from_path(&path).as_deref(),
            Some("abc-123")
        );
    }

    #[test]
    fn pairs_tool_calls_with_outputs_by_step_order() {
        let dir = tempfile::tempdir().unwrap();
        // The output for step 1 is written before its planner step, as seen
        // on real data; the second call never gets an output.
        let path = write_transcript(
            dir.path(),
            "c1",
            &[
                USER,
                r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-23T09:14:41Z","content":"listing"}"#,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T09:14:34Z","model":"gemini-x","content":"Looking.","thinking":"secret","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"ls\""}},{"name":"read_file","args":{"Path":"/a"}}]}"#,
                r#"{"step_index":3,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-23T09:14:42Z","content":"reminder"}"#,
                "{not json",
                r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T09:15:00Z","content":"Done."}"#,
            ],
        );
        let transcript = parse_antigravity_transcript(&path).unwrap();
        assert_eq!(transcript.model.as_deref(), Some("gemini-x"));
        let ts = |s: &str| parse_timestamp(Some(s));
        assert_eq!(
            transcript.events,
            vec![
                AntigravityEvent::User {
                    text: "fix the bug".into(),
                    timestamp: ts("2026-11-23T09:14:30Z"),
                },
                AntigravityEvent::Assistant {
                    text: "Looking.".into(),
                    timestamp: ts("2026-11-23T09:14:34Z"),
                },
                AntigravityEvent::ToolCall {
                    id: "ag_1_0".into(),
                    name: "run_command".into(),
                    input: serde_json::json!({"CommandLine": "ls"}),
                    timestamp: ts("2026-11-23T09:14:34Z"),
                },
                AntigravityEvent::ToolCall {
                    id: "ag_1_1".into(),
                    name: "read_file".into(),
                    input: serde_json::json!({"Path": "/a"}),
                    timestamp: ts("2026-11-23T09:14:34Z"),
                },
                AntigravityEvent::ToolResult {
                    tool_use_id: "ag_1_0".into(),
                    content: "listing".into(),
                    is_error: false,
                    timestamp: ts("2026-11-23T09:14:41Z"),
                },
                AntigravityEvent::ToolResult {
                    tool_use_id: "ag_1_1".into(),
                    content: ANTIGRAVITY_INTERRUPTED_TOOL_OUTPUT.into(),
                    is_error: true,
                    timestamp: ts("2026-11-23T09:15:00Z"),
                },
                AntigravityEvent::Assistant {
                    text: "Done.".into(),
                    timestamp: ts("2026-11-23T09:15:00Z"),
                },
            ]
        );
        assert_eq!(transcript.created_at, ts("2026-11-23T09:14:30Z"));
        assert_eq!(transcript.updated_at, ts("2026-11-23T09:15:00Z"));
    }

    #[test]
    fn errors_exit_codes_media_and_extra_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(
            dir.path(),
            "c2",
            &[
                USER,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T09:14:34Z","tool_calls":[{"name":"run_command","args":{}}]}"#,
                r#"{"step_index":2,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-11-23T09:14:35Z","content":"boom","exit_code":2,"error":"file does not exist"}"#,
                r#"{"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-23T09:14:36Z","content":"extra","media":[{"mime_type":"image/png","uri":"file:///tmp/shot%201.png"}]}"#,
                r#"{"step_index":4,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-11-23T09:14:37Z","error":"stream interrupted"}"#,
                r#"{"step_index":5,"source":"SYSTEM","type":"CHECKPOINT","status":"DONE","created_at":"2026-11-23T09:14:38Z","content":"summary"}"#,
            ],
        );
        let transcript = parse_antigravity_transcript(&path).unwrap();
        let results: Vec<_> = transcript
            .events
            .iter()
            .filter_map(|e| match e {
                AntigravityEvent::ToolResult {
                    content, is_error, ..
                } => Some((content.clone(), *is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            vec![(
                "boom\nError: file does not exist\nExit code: 2\n\nextra\n[image/png: /tmp/shot 1.png]"
                    .to_string(),
                true
            )]
        );
        assert!(matches!(
            transcript.events.last(),
            Some(AntigravityEvent::Assistant { text, .. }) if text == "[Antigravity error] stream interrupted"
        ));
        assert!(!transcript.events.iter().any(|e| matches!(
            e,
            AntigravityEvent::Assistant { text, .. } | AntigravityEvent::User { text, .. }
                if text.contains("summary")
        )));
    }

    #[test]
    fn external_record_uses_meta_and_tool_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(
            dir.path(),
            "c3",
            &[
                USER,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T09:14:34Z","content":"ok","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}"#,
                r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-23T09:14:35Z","content":"out"}"#,
            ],
        );
        let plain = load_antigravity_external_session(&path, false, None)
            .unwrap()
            .unwrap();
        assert_eq!(plain.session_id, "c3");
        assert_eq!(plain.source, "antigravity");
        assert_eq!(plain.title.as_deref(), Some("fix the bug"));
        assert_eq!(plain.messages.len(), 2);
        assert_eq!(plain.working_dir, None);

        let meta = AntigravityConversationMeta {
            title: Some("Indexed title".into()),
            working_dir: Some("/repo".into()),
            updated_at: None,
        };
        let full = load_antigravity_external_session(&path, true, Some(&meta))
            .unwrap()
            .unwrap();
        assert_eq!(full.title.as_deref(), Some("Indexed title"));
        assert_eq!(full.working_dir.as_deref(), Some("/repo"));
        assert_eq!(full.messages.len(), 4);
        assert!(
            full.messages[2]
                .text
                .starts_with("[tool call: run_command]")
        );
        assert_eq!(full.messages[3].text, "[tool result] out");
    }

    #[test]
    fn empty_or_system_only_transcript_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(
            dir.path(),
            "c4",
            &[
                r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-23T09:14:30Z","content":"x"}"#,
            ],
        );
        assert!(
            load_antigravity_external_session(&path, true, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn invalid_utf8_or_truncated_line_does_not_fail_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(
            dir.path(),
            "c5",
            &[
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T09:14:30Z","content":"<USER_REQUEST>\nkeep me\n</USER_REQUEST>"}"#,
            ],
        );
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"\xff\xfe not utf8\n{\"step_index\":1,\"source\":\"MO")
            .unwrap();
        let transcript = parse_antigravity_transcript(&path).unwrap();
        assert_eq!(transcript.first_user_text(), Some("keep me"));
    }
}
