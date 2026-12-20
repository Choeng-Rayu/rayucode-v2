//! Pure JSON-to-JSON translation between the harness API and the legacy
//! internal protocol. Kept side-effect free so it is trivially unit-testable.

mod control_replies;
mod credentials;
mod turn_identity;
#[cfg(test)]
mod turn_identity_tests;

use crate::background_progress::parse_background_notification;
use control_replies::SimpleKind;
use rayucode_harness_api::{
    ApiEvent, ErrorCode, ExternalProjectInfo, HistoryMessage, ImportSkipInfo, MessageOrigin,
    MessageVisibility, ModelRouteInfo, ServerFrame, SessionInfo, TextMatch,
};

pub(super) fn api_error_from_daemon_message(
    code: ErrorCode,
    message: String,
    retry_after_secs: Option<u64>,
    notice: Option<Box<rayucode_harness_api::TurnNotice>>,
) -> ApiEvent {
    let gov = rayucode_base::rayu::extract_model_access_error_from_text(&message);
    let notice = notice
        .or_else(|| rayucode_base::rayu::extract_turn_notice_from_text(&message).map(Box::new));
    let retry_after_secs = retry_after_secs.or_else(|| {
        notice
            .as_deref()
            .filter(|n| n.transient)
            .and_then(|n| n.reset_seconds)
    });
    let detail_code = gov
        .as_ref()
        .map(|g| g.code.clone())
        .or_else(|| notice.as_deref().and_then(|n| n.reason.clone()));
    let model_code = gov
        .as_ref()
        .and_then(|g| g.model_code.clone())
        .or_else(|| notice.as_deref().and_then(|n| n.model_code.clone()));
    let request_url = gov
        .and_then(|g| g.request_url)
        .or_else(|| notice.as_deref().and_then(|n| n.action_url.clone()));
    ApiEvent::Error {
        code,
        message,
        detail_code,
        model_code,
        request_url,
        retry_after_secs,
        notice,
    }
}
use rusqlite::{Connection, params};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{
    Mutex, MutexGuard, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
pub(crate) fn rayu_home_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Default number of messages a `peek_session` returns. A preview is a glance,
/// so this is a tail rather than a transcript: enough to recognise which
/// conversation it is, few enough that peeking a dozen sessions stays cheap.
const PEEK_LIMIT: u64 = 12;

/// Requests the daemon only accepts on an attached (subscribed) connection.
///
/// `peek_session` and `list_sessions` are deliberately absent: they are served
/// from stored records precisely so a client can look around before attaching.
const REQUIRES_ATTACH: &[&str] = &[
    "runtime_command",
    "detach_session",
    "configure_tools",
    "list_tools",
    "tool_result",
    "question_response",
    "permission_response",
    "set_permission_mode",
    "send_message",
    "cancel",
    "soft_interrupt",
    "cancel_soft_interrupts",
    "background_tool",
    "clear",
    "rewind",
    "rewind_undo",
    "get_history",
    "list_models",
    "set_model",
    "set_context_cap",
    "set_reasoning_effort",
    "compact",
    "rename_session",
    "set_session_env",
    "set_session_saved",
    "get_runtime_info",
    "fork_session",
    "transfer_session",
    "read_file",
    "find_files",
    "search_text",
    "file_status",
    "get_file_changes",
    "get_file_change_diff",
    "file_change_action",
];

const DEFAULT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_FIND_LIMIT: usize = 200;
const MAX_FIND_LIMIT: usize = 2_000;
const MAX_WALK_FILES: usize = 20_000;
const MAX_WALK_ENTRIES: usize = 50_000;
const MAX_SEARCH_BYTES: u64 = 64 * 1024 * 1024;

/// Flatten a stored message's `content` to plain text.
///
/// The daemon writes content either as a bare string or as an array of typed
/// blocks, so both shapes are accepted; anything without text (a tool call, an
/// image) contributes nothing rather than a placeholder.
fn flatten_content(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(blocks) = content.as_array() else {
        return String::new();
    };
    blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("")
}
use serde_json::{Value, json};

/// Where a translated client request should go.
#[derive(Debug)]
// Short-lived per-request value; boxing ServerFrame would touch every reply site.
#[allow(clippy::large_enum_variant)]
pub enum Outbound {
    /// Forward to the legacy daemon connection.
    Legacy(Value),
    /// Answer the API client directly (no daemon round trip needed).
    Reply(ServerFrame),
    /// Broadcast an unsolicited server frame to all connected API clients.
    Broadcast(ServerFrame),
}

type SessionFileStatus = (bool, String, Option<u64>, Option<u64>);
type SessionFileStatusResult = Result<SessionFileStatus, (ErrorCode, String)>;

// Legacy daemon replies are broadcast to every connected client. Request ids
// must therefore be unique across bridge connections, not merely within one
// `BridgeState`, or two panels issuing the same numbered request can each
// mistake the other's reply for their own.
static NEXT_LEGACY_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_TEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Per-connection translation state.
#[derive(Debug, Default)]
pub struct BridgeState {
    turn_fence: turn_identity::TurnFence,
    /// Per-session monotonic stream frame counter (1-based on emitted stream events).
    stream_seq: AtomicU64,
    /// Refreshed from an authoritative source-daemon Ping before each list.
    pub user_connected_sessions: std::collections::HashSet<String>,
    /// Live active products per session (`session_id -> ["cli", "desktop", "vscode"]`)
    /// from the shared daemon's Ping reply (`multi_product_sessions`).
    pub session_active_products: std::collections::HashMap<String, Vec<String>>,
    /// Per-connection client product negotiated in `Hello.product` (`shared_daemon_v1`).
    pub client_product: Option<rayucode_base::product::Product>,
    pub runtime_commands_supported: bool,
    pub global_runtime_commands_supported: bool,
    pub exact_session_fork_supported: bool,
    /// Set only after a safe legacy ping capability probe succeeds.
    pub session_tools_supported: bool,
    /// The daemon accepts soft interrupt ids and per-id cancellation, and
    /// replies to `background_tool` with a result.
    pub soft_interrupt_ids_supported: bool,
    /// The daemon supports tail-first / paged `get_history_page`.
    pub history_pagination_supported: bool,
    /// Leftover queue size reported just before the current turn's `done`.
    pending_soft_interrupts_at_done: Option<u32>,
    /// Whether an unannounced transport loss should crash the attached session.
    pub crash_on_disconnect: bool,
    /// Client-side inline response renderer, negotiated in Hello.
    pub supports_user_response: bool,
    pub supports_user_questions: bool,
    /// Client handles interactive `permission_request` prompts, negotiated in Hello.
    pub supports_permissions: bool,
    /// Client name from Hello, forwarded on subscribe (e.g. `rayu-ios/0.3.0`).
    pub client_name: Option<String>,
    /// Session id assigned by the daemon for this connection.
    pub session_id: Option<String>,
    /// Last `permission_mode_changed` forwarded to the client, so the reply
    /// to `set_permission_mode` and the daemon's own broadcast (newer
    /// daemons send both) surface as a single event.
    last_permission_mode: Option<(String, rayucode_harness_api::PermissionMode)>,
    /// Legacy id of the in-flight `message` request, so `done` maps to
    /// `turn_done`.
    pending_message_id: Option<u64>,
    /// Current text message and all text in the current provider attempt.
    /// Completed messages remain retractable until the response commits.
    text_message_id: Option<String>,
    // Tuple fields: correlation id, text, whether TextDone was emitted.
    text_attempt: Vec<(String, String, bool)>,
    text_response_ended: bool,
    /// A turn can belong to another attachment or a server-initiated wake.
    observed_turn_active: bool,
    /// Deduplicate specific limit/cancel notices from the subsequent failure.
    turn_stop_reported: bool,
    /// Structured notice captured from the most recent `turn_stopped` event so the
    /// paired `error` frame carries the exact same authoritative `TurnNotice`.
    pending_turn_notice: Option<Box<rayucode_harness_api::TurnNotice>>,
    activity_version: u64,
    pending_activity_snapshots: std::collections::HashMap<u64, u64>,
    /// Control requests also emit done, sometimes after their richer reply.
    /// Retain those ids until done so they never terminate an observed turn.
    pending_control_done_ids: std::collections::HashSet<u64>,
    /// Soft interrupts normally join an active turn, but the daemon promotes
    /// one received while idle into a new turn. Retain their ids so a matching
    /// `done` can become `turn_done` without confusing queued interrupts with
    /// the active ordinary message.
    pending_soft_interrupt_ids: Vec<u64>,
    /// Legacy and API ids for a context-only message. Its daemon completion
    /// event is a request reply, not a model turn boundary.
    pending_no_reply_message_id: Option<(u64, u64)>,
    /// Legacy id of an in-flight `create/attach` subscribe.
    pending_attach_id: Option<(u64, u64, Option<String>)>,
    /// Subscribe errors can arrive before the correlated state response.
    pending_attach_subscribe_id: Option<u64>,
    /// Subscribe history may arrive before or after the correlated state reply.
    /// Keep its correlation independently, and consume even non-recovery history
    /// so duplicates cannot later inject a continuation into a completed turn.
    pending_recovery_history: Option<(u64, Option<String>)>,
    /// Legacy and API ids for an in-flight session fork.
    pending_fork_id: Option<(u64, u64)>,
    /// Legacy id of the unsolicited model-catalog probe sent after attach. Its
    /// reply becomes a `model_info` event rather than a request reply, so it is
    /// tracked apart from `pending_simple`.
    pending_model_probe: Option<u64>,
    /// Legacy id -> API id for simple acked requests (ping, clear, ...).
    pending_simple: Vec<(u64, u64, SimpleKind)>,
    /// Every session the daemon has told us about, newest snapshot wins.
    ///
    /// The legacy protocol has no session-list request, but it volunteers the
    /// full set on every `state` event, so the bridge remembers it rather than
    /// answering `list_sessions` with only the one session this connection
    /// happens to be attached to.
    known_sessions: Vec<String>,
    /// Working directory per session, as far as it is known.
    session_dirs: std::collections::BTreeMap<String, String>,
    /// Directory sent with an in-flight `create_session` subscribe. A fresh
    /// session has no persisted metadata until its first prompt, so the
    /// attach reply falls back to this instead of reporting no directory.
    pending_create_dir: Option<String>,
    /// Models the daemon last reported for this session.
    ///
    /// The daemon volunteers the catalog on attach and again whenever it
    /// changes, so `list_models` is answered from here rather than by asking
    /// again: a picker that opens instantly is the difference between a usable
    /// model switcher and a spinner.
    available_models: Vec<String>,
    /// An empty catalog is a valid snapshot, not an uninitialized cache.
    model_catalog_loaded: bool,
    /// Model currently serving the session, tracked alongside the catalog so
    /// a picker can mark the active entry.
    current_model: Option<String>,
    current_provider: Option<String>,
    /// Credential the daemon resolved for the session (`oauth`/`api_key`).
    current_credential: Option<String>,
    /// OAuth account label the daemon routed this session to.
    current_account: Option<String>,
    /// Reasoning effort last reported by the daemon, so identity events can
    /// carry it without a round trip.
    current_effort: Option<String>,
    available_routes: Vec<ModelRouteInfo>,
    /// Deltas can precede the first catalog or a delayed snapshot reply.
    model_usage_updates: BTreeMap<(String, String, String), rayucode_harness_api::ModelUsage>,
    /// Pre-scanned external sessions fetched on Tokio's blocking pool before
    /// translating `list_sessions { include_external: true }`.
    pub prefetched_external_sessions:
        Option<Vec<rayucode_base::import::discovery::ExternalSessionSummary>>,
}

impl BridgeState {
    pub(crate) fn active_products_for(&self, session_id: &str) -> Vec<String> {
        let mut products: BTreeSet<String> = self
            .session_active_products
            .get(session_id)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                rayucode_base::product::Product::parse(p).map(|v| v.as_str().to_string())
            })
            .collect();
        // Merge foreign-PID legacy daemon markers from disk when present so
        // mixed-version machines show every live product attachment.
        for disk_product in rayucode_base::storage::session_active_products(session_id) {
            products.insert(disk_product.as_str().to_string());
        }
        // Include this attached connection's own product if it is attached to
        // `session_id` and no live ping snapshot has captured it yet.
        if self.session_id.as_deref() == Some(session_id)
            && let Some(product) = self.client_product
        {
            products.insert(product.as_str().to_string());
        }
        products.into_iter().collect()
    }

    fn apply_client_product_field(&self, payload: &mut Value) {
        if let Some(product) = self.client_product {
            payload["client_product"] = json!(product.as_str());
        }
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.session_id.is_some()
    }

    pub fn with_crash_on_disconnect(crash_on_disconnect: bool) -> Self {
        Self {
            crash_on_disconnect,
            ..Self::default()
        }
    }
}

#[derive(Debug, Default)]
struct ArchiveState {
    sessions: BTreeMap<String, u64>,
    archive_after_days: Option<u32>,
}

/// The small, canonical subset of a persisted `Session` needed by list and
/// attach responses. Serde skips the heavyweight transcript fields without
/// materializing them.
#[derive(Debug, Default, Deserialize)]
struct PersistedSessionMetadata {
    #[serde(default)]
    working_dir: Option<String>,
    /// Generated or imported title.
    #[serde(default)]
    title: Option<String>,
    /// User-provided rename, which is what `Session::display_title` prefers.
    #[serde(default)]
    custom_title: Option<String>,
    #[serde(default)]
    todo_title: Option<String>,
    #[serde(default)]
    saved: bool,
    #[serde(default)]
    save_label: Option<String>,
    #[serde(skip)]
    updated_at_ms: Option<i64>,
    #[serde(skip)]
    last_active_at_ms: Option<i64>,
}

impl PersistedSessionMetadata {
    fn display_title(&self) -> Option<String> {
        self.custom_title
            .as_deref()
            .and_then(Self::normalized_title)
            // Bookmarks labelled before labels doubled as titles.
            .or_else(|| self.save_label())
            .or_else(|| self.todo_title.as_deref().and_then(Self::normalized_title))
            .or_else(|| self.title.as_deref().and_then(Self::normalized_title))
    }

    fn save_label(&self) -> Option<String> {
        self.saved
            .then(|| self.save_label.as_deref().and_then(Self::normalized_title))
            .flatten()
    }

    fn normalized_title(title: &str) -> Option<String> {
        let title = title.trim();
        (!title.is_empty()).then(|| title.to_string())
    }
}

#[derive(Clone, Debug)]
struct RecentSessionIndexEntry {
    session_id: String,
    working_dir: Option<String>,
    generated_title: Option<String>,
    custom_title: Option<String>,
    todo_title: Option<String>,
    saved: bool,
    save_label: Option<String>,
    updated_at_ms: i64,
    last_active_at_ms: Option<i64>,
}

impl From<&RecentSessionIndexEntry> for PersistedSessionMetadata {
    fn from(entry: &RecentSessionIndexEntry) -> Self {
        Self {
            working_dir: entry.working_dir.clone(),
            title: entry.generated_title.clone(),
            custom_title: entry.custom_title.clone(),
            todo_title: entry.todo_title.clone(),
            saved: entry.saved,
            save_label: entry.save_label.clone(),
            updated_at_ms: Some(entry.updated_at_ms),
            last_active_at_ms: entry.last_active_at_ms,
        }
    }
}

/// Whether translating this daemon event may perform synchronous file I/O.
///
/// Keep in sync with the arms of [`BridgeState::legacy_event_to_api`] that
/// read persisted session records or side-panel files. Everything else is
/// pure in-memory translation and must not pay for `block_in_place`.
pub fn legacy_event_may_block(event: &Value) -> bool {
    if event["type"] == "turn_event" {
        return legacy_event_may_block(&event["event"]);
    }
    matches!(
        event["type"].as_str(),
        Some("state" | "side_panel_state" | "split_response" | "history")
    )
}

impl BridgeState {
    fn legacy_id(&mut self) -> u64 {
        NEXT_LEGACY_ID.fetch_add(1, Ordering::Relaxed)
    }

    /// Translate one API request (raw JSON) into outbound actions.
    pub fn api_request_to_legacy(&mut self, request: &Value) -> Vec<Outbound> {
        let outbound = self.translate_request(request);
        for action in &outbound {
            if let Outbound::Legacy(value) = action
                && matches!(value["type"].as_str(), Some("state" | "get_history"))
                && let Some(id) = value["id"].as_u64()
            {
                self.pending_activity_snapshots
                    .insert(id, self.activity_version);
            }
            if let Outbound::Legacy(value) = action
                && matches!(
                    value["type"].as_str(),
                    Some(
                        "subscribe"
                            | "clear"
                            | "prepare_disconnect"
                            | "notify_auth_changed"
                            | "applet_action"
                            | "close_applet"
                            | "invalidate_openai_usage"
                            | "invalidate_anthropic_usage"
                    )
                )
                && let Some(id) = value["id"].as_u64()
            {
                self.pending_control_done_ids.insert(id);
            }
        }
        outbound
    }

    fn translate_request(&mut self, request: &Value) -> Vec<Outbound> {
        let api_id = request["id"].as_u64().unwrap_or(0);
        let req = request["req"].as_str().unwrap_or("");

        // Stateful requests only mean something once this connection is
        // attached. Forwarding one before then is not merely useless: the
        // daemon answers "Client must Subscribe with a working_dir before
        // sending stateful requests" and *closes the connection*, so a client
        // that mistypes a session id loses every other session it was
        // streaming, and the SDK reports a bare EPIPE. Answer locally instead,
        // with the code that actually says what went wrong.
        // `pending_attach_id` means a subscribe is already on the wire, so the
        // daemon will have a session by the time this arrives: a client that
        // pipelines `create_session` and `send_message` without awaiting must
        // still work. Only a connection that never asked to attach is refused.
        if self.session_id.is_none()
            && self.pending_attach_id.is_none()
            && REQUIRES_ATTACH.contains(&req)
        {
            let requested = request["session_id"].as_str().unwrap_or("");
            return vec![Outbound::Reply(ServerFrame::reply(
                api_id,
                ApiEvent::Error {
                    code: ErrorCode::UnknownSession,
                    message: if requested.is_empty() {
                        format!(
                            "`{req}` needs an attached session; call create_session or attach_session first"
                        )
                    } else {
                        format!(
                            "not attached to session `{requested}`; call attach_session first (it is not attached, or does not exist)"
                        )
                    },
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            ))];
        }

        // A request naming a session other than the attached one would be
        // silently applied to the attached session, because the legacy
        // protocol has no session field: `clear` on a typo'd id would wipe the
        // wrong transcript. Refuse rather than destroy the wrong thing.
        if let Some(attached) = self.session_id.as_deref()
            && REQUIRES_ATTACH.contains(&req)
            && let Some(requested) = request["session_id"].as_str()
            && !requested.is_empty()
            && requested != attached
        {
            return vec![Outbound::Reply(ServerFrame::reply(
                api_id,
                ApiEvent::Error {
                    code: ErrorCode::UnknownSession,
                    message: format!(
                        "this connection is attached to `{attached}`, not `{requested}`; attach to it first or use another connection"
                    ),
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            ))];
        }

        if req == "global_runtime_command" {
            if !self.global_runtime_commands_supported {
                return Self::error_reply(
                    api_id,
                    ErrorCode::UnknownRequest,
                    "daemon does not advertise global_runtime_commands capability",
                );
            }
            let parsed =
                serde_json::from_value::<rayucode_harness_api::ApiRequest>(request.clone());
            let Ok(rayucode_harness_api::ApiRequest::GlobalRuntimeCommand { command, args }) =
                parsed
            else {
                return Self::error_reply(
                    api_id,
                    ErrorCode::InvalidRequest,
                    "Invalid global runtime command request",
                );
            };
            if !command.supports_global_scope() {
                return Self::error_reply(
                    api_id,
                    ErrorCode::InvalidRequest,
                    &format!(
                        "runtime command `{}` requires an attached session",
                        command.as_str()
                    ),
                );
            }
            let id = self.legacy_id();
            self.pending_simple
                .push((id, api_id, SimpleKind::GlobalRuntimeCommand));
            let mut legacy = json!({
                "type": "global_runtime_command",
                "id": id,
                "command": command,
                "args": args
            });
            self.apply_client_product_field(&mut legacy);
            return vec![Outbound::Legacy(legacy)];
        }

        if req == "runtime_command" {
            if !self.runtime_commands_supported {
                return Self::error_reply(
                    api_id,
                    ErrorCode::UnknownRequest,
                    "The connected daemon does not support structured commands. Updating Desktop alone does not replace a running daemon. When active work has finished, update RayuCode on the runtime host, then run `rayu server reload` for a state-preserving upgrade and reconnect Desktop. Do not stop or kill the daemon while sessions are active.",
                );
            }
            let parsed =
                serde_json::from_value::<rayucode_harness_api::ApiRequest>(request.clone());
            let Ok(rayucode_harness_api::ApiRequest::RuntimeCommand {
                command,
                args,
                session_id,
            }) = parsed
            else {
                return Self::error_reply(
                    api_id,
                    ErrorCode::InvalidRequest,
                    "Invalid runtime command request",
                );
            };
            if session_id.is_empty() {
                return Self::error_reply(
                    api_id,
                    ErrorCode::InvalidRequest,
                    "session_id must not be empty",
                );
            }
            let id = self.legacy_id();
            self.pending_simple
                .push((id, api_id, SimpleKind::RuntimeCommand));
            let mut legacy =
                json!({"type": "runtime_command", "id": id, "command": command, "args": args});
            self.apply_client_product_field(&mut legacy);
            return vec![Outbound::Legacy(legacy)];
        }
        if matches!(req, "configure_tools" | "list_tools" | "tool_result") {
            // Validate the typed surface even though this bridge accepts raw JSON.
            // Never coerce a malformed result/configuration into a valid mutation.
            if let Err(error) =
                serde_json::from_value::<rayucode_harness_api::ApiRequest>(request.clone())
            {
                return Self::error_reply(api_id, ErrorCode::InvalidRequest, &error.to_string());
            }
            if request["session_id"].as_str().is_none_or(str::is_empty) {
                return Self::error_reply(
                    api_id,
                    ErrorCode::InvalidRequest,
                    "session_id must not be empty",
                );
            }
            if let Some((_, _, Some(target))) = &self.pending_attach_id
                && self.session_id.is_none()
                && request["session_id"].as_str() != Some(target.as_str())
            {
                return Self::error_reply(
                    api_id,
                    ErrorCode::UnknownSession,
                    "request does not match the pending attachment",
                );
            }
            if !self.session_tools_supported {
                return Self::error_reply(
                    api_id,
                    ErrorCode::UnknownRequest,
                    "daemon does not advertise the session_tools capability",
                );
            }
            let id = self.legacy_id();
            let mut legacy = json!({"type": req, "id": id});
            match req {
                "configure_tools" => legacy["tools"] = request["tools"].clone(),
                "tool_result" => {
                    legacy["call_id"] = request["call_id"].clone();
                    legacy["output"] = request["output"].clone();
                    if let Some(error) = request.get("error") {
                        legacy["error"] = error.clone();
                    }
                }
                _ => {}
            }
            self.pending_simple.push((
                id,
                api_id,
                if req == "list_tools" {
                    SimpleKind::Tools
                } else {
                    SimpleKind::ToolControl
                },
            ));
            return vec![Outbound::Legacy(legacy)];
        }

        match req {
            "get_capabilities" => {
                let session_id = request["session_id"].as_str();
                vec![Outbound::Reply(ServerFrame::reply(
                    api_id,
                    crate::capabilities::build_capabilities_event(session_id),
                ))]
            }
            "get_config" => {
                let sections: Option<Vec<String>> = match request.get("sections") {
                    None | Some(Value::Null) => None,
                    Some(value) => match serde_json::from_value(value.clone()) {
                        Ok(parsed) => Some(parsed),
                        Err(err) => {
                            return Self::error_reply(
                                api_id,
                                ErrorCode::InvalidRequest,
                                &format!("invalid sections parameter: {err}"),
                            );
                        }
                    },
                };
                match rayucode_base::config::rpc_config::read_curated_config(sections.as_deref()) {
                    Ok(snapshot) => vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        crate::capabilities::rpc_snapshot_to_api_event(snapshot),
                    ))],
                    Err(err) => {
                        Self::error_reply(api_id, ErrorCode::InvalidRequest, &err.to_string())
                    }
                }
            }
            "patch_config" => {
                let Some(patch) = request.get("patch").and_then(Value::as_object) else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "patch_config requires a JSON object `patch` field",
                    );
                };
                match rayucode_base::config::rpc_config::patch_curated_config(patch) {
                    Ok(outcome) => {
                        let broadcast = (!outcome.changed_keys.is_empty()).then(|| {
                            let mut changed_values = serde_json::Map::new();
                            for key in &outcome.changed_keys {
                                if let Some(val) = outcome.snapshot.values.get(key) {
                                    changed_values.insert(key.clone(), val.clone());
                                }
                            }
                            ServerFrame::event(ApiEvent::ConfigChanged {
                                changed_keys: outcome.changed_keys,
                                requires_restart: outcome.requires_restart,
                                values: changed_values,
                            })
                        });
                        let mut out = vec![Outbound::Reply(ServerFrame::reply(
                            api_id,
                            crate::capabilities::rpc_snapshot_to_api_event(outcome.snapshot),
                        ))];
                        if let Some(frame) = broadcast {
                            out.push(Outbound::Broadcast(frame));
                        }
                        out
                    }
                    Err(err) => {
                        Self::error_reply(api_id, ErrorCode::InvalidRequest, &err.to_string())
                    }
                }
            }
            "archive_session" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                if Self::session_record_path(session_id).is_none_or(|path| !path.is_file()) {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownSession,
                        "session does not exist",
                    );
                }
                let _write_guard = Self::state_write_guard();
                let mut archive = Self::load_archive_state();
                archive
                    .sessions
                    .insert(session_id.to_string(), Self::now_ms());
                match Self::save_archive_state(&archive) {
                    Ok(()) => vec![Outbound::Reply(ServerFrame::reply(api_id, ApiEvent::Ok))],
                    Err(message) => Self::error_reply(api_id, ErrorCode::Internal, &message),
                }
            }
            "restore_session" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                if Self::session_record_path(session_id).is_none_or(|path| !path.is_file()) {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownSession,
                        "session does not exist",
                    );
                }
                let _write_guard = Self::state_write_guard();
                let mut archive = Self::load_archive_state();
                archive.sessions.remove(session_id);
                match Self::save_archive_state(&archive) {
                    Ok(()) => vec![Outbound::Reply(ServerFrame::reply(api_id, ApiEvent::Ok))],
                    Err(message) => Self::error_reply(api_id, ErrorCode::Internal, &message),
                }
            }
            "set_retention_policy" => {
                let days = match request.get("archive_after_days") {
                    None | Some(Value::Null) => None,
                    Some(value) => match value.as_u64() {
                        Some(days @ 1..=36_500) => Some(days as u32),
                        _ => {
                            return Self::error_reply(
                                api_id,
                                ErrorCode::InvalidRequest,
                                "archive_after_days must be 1..=36500, or null to disable",
                            );
                        }
                    },
                };
                let _write_guard = Self::state_write_guard();
                let mut archive = Self::load_archive_state();
                archive.archive_after_days = days;
                match Self::save_archive_state(&archive) {
                    Ok(()) => vec![Outbound::Reply(ServerFrame::reply(api_id, ApiEvent::Ok))],
                    Err(message) => Self::error_reply(api_id, ErrorCode::Internal, &message),
                }
            }
            "create_session" | "attach_session" => {
                let id = self.legacy_id();
                let state_id = self.legacy_id();
                let catalog_id = self.legacy_id();
                let requested_session = (req == "attach_session")
                    .then(|| request["session_id"].as_str().map(str::to_string))
                    .flatten();
                self.pending_recovery_history = Some((id, requested_session.clone()));
                self.pending_attach_id = Some((state_id, api_id, requested_session));
                self.pending_attach_subscribe_id = Some(id);
                self.pending_model_probe = Some(catalog_id);
                self.pending_create_dir = None;
                let mut subscribe = json!({
                    "type": "subscribe",
                    "id": id,
                    "supports_pdf_panels": true,
                    "supports_user_response": self.supports_user_response,
                    "supports_user_questions": self.supports_user_questions,
                    "supports_permissions": self.supports_permissions,
                    // API clients have no account-router countdown of their
                    // own, so the daemon switches pool accounts and retries
                    // usage-limited turns for them, like the TUI does.
                    "supports_server_failover": true,
                    "supports_turn_identity": true,
                });
                if self.crash_on_disconnect {
                    subscribe["crash_on_disconnect"] = json!(true);
                }
                if let Some(name) = self.client_name.as_deref().filter(|n| !n.is_empty()) {
                    subscribe["client_name"] = json!(name);
                }
                self.apply_client_product_field(&mut subscribe);
                // Sessions rooted inside a rayucode checkout are self-dev
                // sessions: the daemon only enables the self-dev tools and
                // prompt when the subscribe says so, and a client that opens
                // the repo without saying so gets an agent that cannot build
                // the very app it is running in.
                if req == "create_session" {
                    if let Some(prompt) = request["system_prompt"].as_str() {
                        subscribe["system_prompt"] = json!(prompt);
                    }
                    let working_dir =
                        request["working_dir"]
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| {
                                std::env::current_dir()
                                    .ok()
                                    .map(|d| d.display().to_string())
                            });
                    subscribe["working_dir"] = json!(working_dir);
                    self.pending_create_dir = working_dir.clone();
                    if working_dir
                        .as_deref()
                        .is_some_and(Self::path_is_inside_rayucode_repo)
                    {
                        subscribe["selfdev"] = json!(true);
                    }
                } else if let Some(target) = request["session_id"].as_str() {
                    // The daemon owns both live and persisted session roots.
                    // Empty panels have no file yet, and a cached disk cwd may
                    // be older than the live Agent. Never override either with
                    // the bridge's process cwd just to bootstrap attachment.
                    subscribe["target_session_id"] = json!(target);
                }
                // The daemon assigns the session during subscribe but reports
                // the id via `state`, so chase the subscribe with get_state.
                // The model identity arrives the same way, via the catalog
                // reply, so ask for it now rather than making the client poll.
                vec![
                    Outbound::Legacy(subscribe),
                    Outbound::Legacy(json!({"type": "state", "id": state_id})),
                    Outbound::Legacy(
                        json!({"type": "get_model_catalog", "id": catalog_id, "subscribe_usage_updates": true}),
                    ),
                ]
            }
            "send_message" => {
                let id = self.legacy_id();
                let no_reply = request["no_reply"].as_bool().unwrap_or(false);
                if no_reply {
                    self.pending_no_reply_message_id = Some((id, api_id));
                } else {
                    self.pending_message_id = Some(id);
                }
                let mut message = json!({
                    "type": "message",
                    "id": id,
                    "content": request["content"].as_str().unwrap_or(""),
                });
                if no_reply {
                    message["no_reply"] = json!(true);
                }
                if let Some(reminder) = request["system_reminder"].as_str() {
                    message["system_reminder"] = json!(reminder);
                }
                if let Some(images) = request["images"].as_array()
                    && !images.is_empty()
                {
                    message["images"] = json!(images);
                }
                vec![Outbound::Legacy(message)]
            }
            "fork_session" => {
                let up_to_message_index = request
                    .get("up_to_message_index")
                    .and_then(Value::as_u64)
                    .map(|idx| idx as usize);
                let up_to_message_id = request
                    .get("up_to_message_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if (up_to_message_index.is_some() || up_to_message_id.is_some())
                    && !self.exact_session_fork_supported
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownRequest,
                        "daemon does not advertise exact_session_fork capability",
                    );
                }
                let id = self.legacy_id();
                self.pending_fork_id = Some((id, api_id));
                let mut payload = json!({"type": "split", "id": id});
                if let Some(index) = up_to_message_index {
                    payload["up_to_message_index"] = json!(index);
                }
                if let Some(message_id) = up_to_message_id {
                    payload["up_to_message_id"] = json!(message_id);
                }
                vec![Outbound::Legacy(payload)]
            }
            "transfer_session" => {
                let id = self.legacy_id();
                self.pending_fork_id = Some((id, api_id));
                vec![Outbound::Legacy(json!({"type": "transfer", "id": id}))]
            }
            "cancel" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Ok));
                vec![Outbound::Legacy(json!({"type": "cancel", "id": id}))]
            }
            "soft_interrupt" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Ok));
                self.pending_soft_interrupt_ids.push(id);
                let mut interrupt = json!({
                    "type": "soft_interrupt",
                    "id": id,
                    "content": request["content"].as_str().unwrap_or(""),
                    "urgent": request["urgent"].as_bool().unwrap_or(false),
                });
                if let Some(images) = request["images"].as_array()
                    && !images.is_empty()
                {
                    interrupt["images"] = json!(images);
                }
                if let Some(client_id) = request["client_id"].as_str() {
                    // Older daemons ignore the field, which is harmless here.
                    interrupt["client_id"] = json!(client_id);
                }
                vec![Outbound::Legacy(interrupt)]
            }
            "clear" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Clear));
                vec![Outbound::Legacy(json!({"type": "clear", "id": id}))]
            }
            "rewind" => {
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::OkOnHistory));
                vec![Outbound::Legacy(json!({
                    "type": "rewind",
                    "id": id,
                    "message_index": request["message_index"].as_u64().unwrap_or(1),
                }))]
            }
            "get_history" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::History));
                let limit = request["limit"]
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok());
                let before_index = request["before_index"]
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok());
                if self.history_pagination_supported && (limit.is_some() || before_index.is_some())
                {
                    let mut payload = json!({
                        "type": "get_history_page",
                        "id": id,
                        "limit": limit.unwrap_or(60),
                    });
                    if let Some(before) = before_index {
                        payload["before_index"] = json!(before);
                    }
                    vec![Outbound::Legacy(payload)]
                } else {
                    vec![Outbound::Legacy(json!({"type": "get_history", "id": id}))]
                }
            }
            // Answered from the stored record rather than the daemon: the
            // legacy protocol can only speak about the attached session, and
            // attaching to a session merely to read it would disturb the very
            // thing being previewed.
            "peek_session" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                let limit = request["limit"].as_u64().unwrap_or(PEEK_LIMIT) as usize;
                vec![Outbound::Reply(ServerFrame::reply(
                    api_id,
                    ApiEvent::History {
                        session_id: session_id.to_string(),
                        messages: Self::stored_tail(session_id, limit),
                        images: Vec::new(),
                        has_more: false,
                        next_before_index: None,
                        total_messages: None,
                    },
                ))]
            }
            // Answered locally before attach. The daemon treats `ping` as a
            // "lightweight control" request: when it arrives as the first
            // frame on a connection it is answered and the connection is then
            // closed, which would tear down the client's whole session. A
            // liveness probe must never cost the caller its connection, and
            // reaching the bridge already proves the socket is alive.
            "ping" if self.session_id.is_none() => {
                vec![Outbound::Reply(ServerFrame::reply(api_id, ApiEvent::Pong))]
            }
            "ping" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Ping));
                vec![Outbound::Legacy(json!({"type": "ping", "id": id}))]
            }
            "list_external_projects" => {
                vec![Outbound::Reply(list_external_projects_reply(
                    api_id, request,
                ))]
            }
            "import_external_sessions" => {
                vec![Outbound::Reply(import_external_sessions_reply(
                    api_id, request,
                ))]
            }
            "list_sessions" => {
                let list_started = std::time::Instant::now();
                let include_external = request["include_external"].as_bool().unwrap_or(false);
                let sources: Option<Vec<String>> = request.get("sources").and_then(|value| {
                    match serde_json::from_value(value.clone()) {
                        Ok(parsed) => Some(parsed),
                        Err(err) => {
                            rayucode_base::logging::debug(&format!(
                                "list_sessions invalid sources filter ignored: {err}"
                            ));
                            None
                        }
                    }
                });
                // Opt-in sources (Antigravity) are only *discovered* when named,
                // so older clients never receive an external row they cannot
                // label or open. Already-imported sessions are ordinary Rayu
                // sessions and keep using the client's own filter.
                let discovery_sources =
                    rayucode_base::import::discovery::api_default_source_filter(sources.as_deref());
                // A fresh API connection has not received a daemon `state`
                // snapshot. Start with every persisted record, then merge the
                // live snapshot so unattached dashboards and global event
                // subscribers discover complete session state.
                let include_native_rayu = sources.as_deref().is_none_or(|filter| {
                    rayucode_base::import::discovery::source_matches_filter("rayu", Some(filter))
                });
                let limit = request["limit"].as_u64().map(|limit| limit as usize);
                // When the client explicitly asks for only external source(s) (e.g.
                // `sources: ["codex"]`), avoid loading hundreds of unrelated native
                // Rayu sessions just to discard them after filtering; keep only
                // already-imported sessions whose source matches the filter.
                let mut ids: BTreeSet<String> = if include_native_rayu {
                    Self::stored_session_ids(limit).into_iter().collect()
                } else {
                    Self::stored_session_ids(None)
                        .into_iter()
                        .filter(|id| {
                            rayucode_base::import::discovery::infer_imported_session_source(id)
                                .is_some_and(|(src, _)| {
                                    rayucode_base::import::discovery::source_matches_filter(
                                        src,
                                        sources.as_deref(),
                                    )
                                })
                        })
                        .collect()
                };
                let saved_ids: Vec<String> = if limit.is_some() && include_native_rayu {
                    // Bookmarks are how users find old work, so a recency
                    // limit must never hide them from pickers.
                    Self::saved_session_ids()
                } else {
                    Vec::new()
                };
                let ids_loaded = list_started.elapsed();
                if include_native_rayu {
                    ids.extend(self.known_sessions.iter().cloned());
                    if let Some(attached) = self.session_id.clone() {
                        ids.insert(attached);
                    }
                }
                if let Some(limit) = limit {
                    let mut recent: Vec<_> = ids.into_iter().collect();
                    recent.sort_unstable_by_key(|id| {
                        std::cmp::Reverse(Self::session_modified_ms(id))
                    });
                    recent.truncate(limit);
                    ids = recent.into_iter().collect();
                    ids.extend(saved_ids);
                    if include_native_rayu && let Some(attached) = self.session_id.clone() {
                        ids.insert(attached);
                    }
                }
                // Connected user clients must remain discoverable even when
                // their idle session is older than the persisted recency page.
                if include_native_rayu {
                    ids.extend(self.user_connected_sessions.iter().cloned());
                }
                // Titles are deliberately not cached. A rename is persisted
                // before `SessionRenamed` is broadcast, and every list call
                // should reflect that newest canonical value even on another
                // API connection.
                let indexed_metadata: BTreeMap<_, _> = Self::recent_session_index_entries()
                    .into_iter()
                    .map(|entry| (entry.session_id.clone(), entry))
                    .collect();
                let metadata: BTreeMap<String, PersistedSessionMetadata> = ids
                    .iter()
                    .filter_map(|id| {
                        indexed_metadata
                            .get(id)
                            .map(|entry| {
                                let mut metadata = PersistedSessionMetadata::from(entry);
                                // Rows indexed before labels were tracked have
                                // no label. Only saved sessions can carry one,
                                // so the record read stays rare.
                                if metadata.saved && metadata.save_label.is_none() {
                                    metadata.save_label = Self::resolve_session_metadata(id)
                                        .and_then(|record| record.save_label);
                                }
                                metadata
                            })
                            .or_else(|| Self::resolve_session_metadata(id))
                            .map(|metadata| (id.clone(), metadata))
                    })
                    .collect();
                let mut metadata = metadata;
                Self::backfill_prompt_titles(&ids, &indexed_metadata, &mut metadata);
                let metadata_loaded = list_started.elapsed();
                for id in &ids {
                    if !self.session_dirs.contains_key(id)
                        && let Some(dir) = metadata
                            .get(id)
                            .and_then(|metadata| metadata.working_dir.clone())
                    {
                        self.session_dirs.insert(id.clone(), dir);
                    }
                }
                let _write_guard = Self::state_write_guard();
                let mut archive = Self::load_archive_state();
                if let Some(days) = archive.archive_after_days {
                    let cutoff = Self::now_ms().saturating_sub(u64::from(days) * 86_400_000);
                    let mut changed = false;
                    for id in &ids {
                        if self.session_id.as_ref() == Some(id)
                            || self.user_connected_sessions.contains(id)
                            || archive.sessions.contains_key(id)
                        {
                            continue;
                        }
                        if Self::session_modified_ms(id).is_some_and(|modified| modified < cutoff) {
                            archive.sessions.insert(id.clone(), Self::now_ms());
                            changed = true;
                        }
                    }
                    if changed && let Err(message) = Self::save_archive_state(&archive) {
                        return Self::error_reply(api_id, ErrorCode::Internal, &message);
                    }
                }
                let include_archived = request["include_archived"].as_bool().unwrap_or(false);
                let mut sessions: Vec<_> = ids
                    .into_iter()
                    .filter(|session_id| {
                        include_archived || !archive.sessions.contains_key(session_id)
                    })
                    .map(|session_id| {
                        let inferred =
                            rayucode_base::import::discovery::infer_imported_session_source(
                                &session_id,
                            );
                        let (source, external_session_id, imported) = match inferred {
                            Some((src, ext_id)) => (Some(src.to_string()), Some(ext_id), true),
                            None => (None, None, false),
                        };
                        let active_products = self.active_products_for(&session_id);
                        SessionInfo {
                            user_connected: self.user_connected_sessions.contains(&session_id)
                                || !active_products.is_empty(),
                            active_products,
                            edit_stats: None,
                            parent_session_id: None,
                            agent_label: None,
                            swarm_status: None,
                            working_dir: self.session_dirs.get(&session_id).cloned(),
                            title: metadata
                                .get(&session_id)
                                .and_then(PersistedSessionMetadata::display_title),
                            status: if self.session_id.as_ref() == Some(&session_id) {
                                "attached".into()
                            } else {
                                "idle".into()
                            },
                            transcript_bytes: Self::transcript_bytes(&session_id),
                            saved: metadata.get(&session_id).is_some_and(|value| value.saved),
                            save_label: metadata
                                .get(&session_id)
                                .and_then(PersistedSessionMetadata::save_label),
                            updated_at_ms: metadata
                                .get(&session_id)
                                .and_then(|value| value.updated_at_ms)
                                .or_else(|| {
                                    Self::session_modified_ms(&session_id).map(|value| value as i64)
                                }),
                            last_active_at_ms: metadata
                                .get(&session_id)
                                .and_then(|value| value.last_active_at_ms),
                            archived: archive.sessions.contains_key(&session_id),
                            archived_at_ms: archive.sessions.get(&session_id).copied(),
                            source,
                            external_session_id,
                            external_path: None,
                            external_project_name: None,
                            imported,
                            sync_stale: false,
                            session_id,
                        }
                    })
                    .collect();
                rayucode_harness_api::enrich_sessions_from_local_swarm_state(&mut sessions);
                rayucode_harness_api::enrich_sessions_from_local_edit_stats(&mut sessions);

                if include_external {
                    let scan_limit = limit
                        .unwrap_or(rayucode_base::import::discovery::DEFAULT_EXTERNAL_SCAN_LIMIT);
                    let external = self.prefetched_external_sessions.take().unwrap_or_else(|| {
                        rayucode_base::import::discovery::list_external_sessions(
                            scan_limit,
                            Some(&discovery_sources),
                        )
                    });
                    sessions = merge_session_infos_with_external(
                        sessions,
                        &external,
                        sources.as_deref(),
                        limit,
                    );
                } else {
                    self.prefetched_external_sessions = None;
                    if let Some(filter) = sources.as_deref() {
                        sessions.retain(|session| {
                            rayucode_base::import::discovery::source_matches_filter(
                                session.source.as_deref().unwrap_or("rayu"),
                                Some(filter),
                            )
                        });
                    }
                }
                let completed = list_started.elapsed();
                eprintln!(
                    "harness API bridge: list_sessions ids={:.1}ms metadata={:.1}ms total={:.1}ms count={}",
                    ids_loaded.as_secs_f64() * 1_000.0,
                    metadata_loaded.as_secs_f64() * 1_000.0,
                    completed.as_secs_f64() * 1_000.0,
                    sessions.len()
                );
                vec![Outbound::Reply(ServerFrame::reply(
                    api_id,
                    ApiEvent::Sessions { sessions },
                ))]
            }
            // Answered from the cached catalog. The daemon pushes it on attach
            // and on every change, so asking again would add a round trip to
            // an interaction (opening a picker) that must feel instant.
            "list_models" => {
                // Attach pushes the catalog, but a client that asks in the
                // same breath as attaching can beat it. Returning an empty
                // list would look like "no models exist", so ask the daemon
                // and answer when the catalog lands.
                if !self.model_catalog_loaded {
                    let id = self.legacy_id();
                    self.pending_simple.push((id, api_id, SimpleKind::Models));
                    return vec![Outbound::Legacy(
                        json!({"type": "get_model_catalog", "id": id, "subscribe_usage_updates": true}),
                    )];
                }
                vec![Outbound::Reply(ServerFrame::reply(
                    api_id,
                    ApiEvent::Models {
                        session_id: self.session_id.clone().unwrap_or_default(),
                        models: self.available_models.clone(),
                        current: self.current_model.clone(),
                    },
                ))]
            }
            "get_runtime_info" => {
                if !self.model_catalog_loaded {
                    let id = self.legacy_id();
                    self.pending_simple
                        .push((id, api_id, SimpleKind::RuntimeInfo));
                    return vec![Outbound::Legacy(
                        json!({"type": "get_model_catalog", "id": id, "subscribe_usage_updates": true}),
                    )];
                }
                vec![Outbound::Reply(ServerFrame::reply(
                    api_id,
                    self.runtime_info(),
                ))]
            }
            "notify_auth_changed" => {
                let provider = request["provider"].as_str().unwrap_or("");
                if provider.is_empty()
                    || provider.len() > 64
                    || !provider
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "invalid auth provider identifier",
                    );
                }
                if !rayucode_base::rayu::other_providers_enabled()
                    && !provider.eq_ignore_ascii_case("all")
                    && Self::credential_binding(provider).is_none()
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Only Rayu authentication and RAYU_API_KEY are supported. Third-party providers are disabled.",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Ok));
                let mut legacy = json!({
                    "type": "notify_auth_changed", "id": id, "provider": provider
                });
                self.apply_client_product_field(&mut legacy);
                vec![Outbound::Legacy(legacy)]
            }
            "invalidate_usage" => {
                let raw_provider = request["provider"].as_str().unwrap_or("");
                if Self::credential_binding(raw_provider)
                    .is_some_and(|(canonical, _, _)| canonical == "rayu")
                {
                    return vec![Outbound::Reply(ServerFrame::reply(api_id, ApiEvent::Ok))];
                }
                if !rayucode_base::rayu::other_providers_enabled() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Only Rayu is supported; third-party usage providers are disabled.",
                    );
                }
                let legacy_type = match raw_provider {
                    "claude" | "anthropic" => "invalidate_anthropic_usage",
                    "openai" => "invalidate_openai_usage",
                    _ => {
                        return Self::error_reply(
                            api_id,
                            ErrorCode::InvalidRequest,
                            "unsupported usage provider; supported: claude, openai, rayu",
                        );
                    }
                };
                let account_label = request["account_label"].as_str();
                if account_label.is_some_and(|label| {
                    label.is_empty() || label.len() > 128 || label.chars().any(char::is_control)
                }) {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "invalid account label",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Ok));
                vec![Outbound::Legacy(json!({
                    "type": legacy_type, "id": id, "account_label": account_label
                }))]
            }
            "set_api_key" | "clear_api_key" => {
                let provider = request["provider"].as_str().unwrap_or("");
                let Some((provider, env_keys, file_name)) = Self::credential_binding(provider)
                else {
                    let message = if !rayucode_base::rayu::other_providers_enabled() {
                        rayucode_base::rayu::other_providers_disabled_message()
                    } else {
                        "unsupported API-key provider; supported: claude-api, openai-api, openrouter, cursor, gemini, rayu"
                    };
                    return Self::error_reply(api_id, ErrorCode::InvalidRequest, message);
                };
                if provider != "rayu" && !rayucode_base::rayu::other_providers_enabled() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        rayucode_base::rayu::other_providers_disabled_message(),
                    );
                }
                let configured = req == "set_api_key";
                let key = request["api_key"].as_str().unwrap_or("");
                if configured
                    && (key.trim().is_empty()
                        || key.trim() != key
                        || key.contains(['\n', '\r', '\0']))
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "api_key must be a non-empty, trimmed, non-NUL single line",
                    );
                }
                if let Err(message) =
                    Self::write_credential(file_name, env_keys, configured.then_some(key))
                {
                    return Self::error_reply(api_id, ErrorCode::Internal, &message);
                }
                if provider == "rayu" {
                    let effective_product = self
                        .client_product
                        .unwrap_or_else(rayucode_base::product::Product::current);
                    rayucode_base::rayu::sync_after_api_key_file_update_for(
                        effective_product,
                        configured,
                    );
                }
                let id = self.legacy_id();
                self.pending_simple.push((
                    id,
                    api_id,
                    SimpleKind::Credential {
                        provider: provider.to_string(),
                        configured,
                    },
                ));
                let mut legacy = json!({
                    "type": "notify_auth_changed",
                    "id": id,
                    "provider": provider,
                    "auth": {
                        "provider": provider,
                        "credential_source": "api_key_file",
                        "auth_method": "remote_tui_paste_api_key"
                    }
                });
                self.apply_client_product_field(&mut legacy);
                vec![Outbound::Legacy(legacy)]
            }
            "read_file" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                let relative = request["path"].as_str().unwrap_or("");
                let max = request["max_bytes"]
                    .as_u64()
                    .unwrap_or(DEFAULT_FILE_BYTES)
                    .min(MAX_FILE_BYTES);
                match Self::read_session_file(session_id, relative, max) {
                    Ok((content, size, truncated)) => vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::FileContent {
                            session_id: session_id.to_string(),
                            path: relative.to_string(),
                            content,
                            size,
                            truncated,
                        },
                    ))],
                    Err((code, message)) => Self::error_reply(api_id, code, &message),
                }
            }
            "find_files" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                let query = request["query"].as_str().unwrap_or("");
                let limit = request["limit"]
                    .as_u64()
                    .unwrap_or(DEFAULT_FIND_LIMIT as u64)
                    .min(MAX_FIND_LIMIT as u64) as usize;
                match Self::find_session_files(session_id, query, limit) {
                    Ok(paths) => vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::Files {
                            session_id: session_id.to_string(),
                            paths,
                        },
                    ))],
                    Err((code, message)) => Self::error_reply(api_id, code, &message),
                }
            }
            "search_text" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                let query = request["query"].as_str().unwrap_or("");
                let under = request["path"].as_str();
                let limit = request["limit"]
                    .as_u64()
                    .unwrap_or(DEFAULT_FIND_LIMIT as u64)
                    .min(MAX_FIND_LIMIT as u64) as usize;
                match Self::search_session_text(session_id, query, under, limit) {
                    Ok(matches) => vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::TextMatches {
                            session_id: session_id.to_string(),
                            matches,
                        },
                    ))],
                    Err((code, message)) => Self::error_reply(api_id, code, &message),
                }
            }
            "get_todo_state" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                match Self::todo_home(session_id) {
                    Ok(home) => vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::TodoState {
                            session_id: session_id.to_string(),
                            state: rayucode_todo_policy::store::load_snapshot(&home, session_id),
                        },
                    ))],
                    Err((code, message)) => Self::error_reply(api_id, code, &message),
                }
            }
            "ack_todo_follow_up" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                let effects: rayucode_todo_policy::TodoEffects =
                    match serde_json::from_value(request["effects"].clone()) {
                        Ok(effects) => effects,
                        Err(error) => {
                            return Self::error_reply(
                                api_id,
                                ErrorCode::InvalidRequest,
                                &format!("invalid effects: {error}"),
                            );
                        }
                    };
                let result = Self::todo_home(session_id).and_then(|home| {
                    rayucode_todo_policy::store::apply_effects(&home, session_id, effects)
                        .map_err(|error| (ErrorCode::Internal, error.to_string()))
                });
                match result {
                    Ok(()) => vec![Outbound::Reply(ServerFrame::reply(api_id, ApiEvent::Ok))],
                    Err((code, message)) => Self::error_reply(api_id, code, &message),
                }
            }
            "file_status" => {
                let session_id = request["session_id"].as_str().unwrap_or("");
                let relative = request["path"].as_str().unwrap_or("");
                match Self::session_file_status(session_id, relative) {
                    Ok((exists, kind, size, modified_ms)) => {
                        vec![Outbound::Reply(ServerFrame::reply(
                            api_id,
                            ApiEvent::FileStatus {
                                session_id: session_id.to_string(),
                                path: relative.to_string(),
                                exists,
                                kind,
                                size,
                                modified_ms,
                            },
                        ))]
                    }
                    Err((code, message)) => Self::error_reply(api_id, code, &message),
                }
            }
            "get_file_changes" => {
                let Ok(rayucode_harness_api::ApiRequest::GetFileChanges { session_id }) =
                    serde_json::from_value(request.clone())
                else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Invalid get_file_changes request",
                    );
                };
                if session_id.is_empty() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "session_id must not be empty",
                    );
                }
                if let Some((_, _, Some(target))) = &self.pending_attach_id
                    && self.session_id.is_none()
                    && session_id != *target
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownSession,
                        "request does not match the pending attachment",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::FileChanges));
                vec![Outbound::Legacy(json!({
                    "type": "get_file_changes",
                    "id": id,
                }))]
            }
            "get_file_change_diff" => {
                let Ok(rayucode_harness_api::ApiRequest::GetFileChangeDiff { session_id, path }) =
                    serde_json::from_value(request.clone())
                else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Invalid get_file_change_diff request",
                    );
                };
                if session_id.is_empty() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "session_id must not be empty",
                    );
                }
                if path.trim().is_empty() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "path must not be empty",
                    );
                }
                if let Some((_, _, Some(target))) = &self.pending_attach_id
                    && self.session_id.is_none()
                    && session_id != *target
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownSession,
                        "request does not match the pending attachment",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::FileChangeDiff));
                vec![Outbound::Legacy(json!({
                    "type": "get_file_change_diff",
                    "id": id,
                    "path": path,
                }))]
            }
            "file_change_action" => {
                let Ok(rayucode_harness_api::ApiRequest::FileChangeAction {
                    session_id,
                    action,
                    path,
                    force,
                }) = serde_json::from_value(request.clone())
                else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Invalid file_change_action request",
                    );
                };
                if session_id.is_empty() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "session_id must not be empty",
                    );
                }
                if let Some((_, _, Some(target))) = &self.pending_attach_id
                    && self.session_id.is_none()
                    && session_id != *target
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownSession,
                        "request does not match the pending attachment",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::FileChangeAction));
                let mut legacy = json!({
                    "type": "file_change_action",
                    "id": id,
                    "action": action,
                    "force": force,
                });
                if let Some(path) = path {
                    legacy["path"] = json!(path);
                }
                vec![Outbound::Legacy(legacy)]
            }
            "set_context_cap" => {
                let cap = &request["max_context_tokens"];
                if !cap.is_null() && cap.as_u64().and_then(|n| usize::try_from(n).ok()).is_none() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "max_context_tokens must be a non-negative integer or null",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::ContextCap));
                vec![Outbound::Legacy(json!({
                    "type": "set_context_cap", "id": id,
                    "session_id": request["session_id"],
                    "max_context_tokens": cap,
                }))]
            }
            "set_model" => {
                let model = request["model"].as_str().unwrap_or("");
                if model.is_empty() {
                    return vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::Error {
                            code: ErrorCode::InvalidRequest,
                            message: "set_model needs a non-empty `model`".into(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        },
                    ))];
                }
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Model));
                vec![Outbound::Legacy(json!({
                    "type": "set_model",
                    "id": id,
                    "model": model,
                }))]
            }
            "set_reasoning_effort" => {
                let effort = request["effort"].as_str().unwrap_or("");
                if effort.is_empty() {
                    return vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::Error {
                            code: ErrorCode::InvalidRequest,
                            message: "set_reasoning_effort needs a non-empty `effort`".into(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        },
                    ))];
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::ReasoningEffort));
                vec![Outbound::Legacy(json!({
                    "type": "set_reasoning_effort",
                    "id": id,
                    "effort": effort,
                }))]
            }
            "compact" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::Compact));
                vec![Outbound::Legacy(json!({"type": "compact", "id": id}))]
            }
            "rename_session" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::OkOnDone));
                let mut rename = json!({"type": "rename_session", "id": id});
                // An absent title clears it and restores the generated one, so
                // null and "" must stay distinguishable on the wire.
                if let Some(title) = request["title"].as_str() {
                    rename["title"] = json!(title);
                }
                vec![Outbound::Legacy(rename)]
            }
            "applet_action" | "close_applet" => {
                let session_id = request["session_id"]
                    .as_str()
                    .filter(|sid| !sid.is_empty())
                    .map(str::to_string)
                    .or_else(|| self.session_id.clone());
                let instance = request["instance"].as_str().unwrap_or("");
                let (Some(session_id), false) = (session_id, instance.is_empty()) else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "session_id and instance are required",
                    );
                };
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::OkOnDone));
                let mut out = json!({
                    "type": req,
                    "id": id,
                    "session_id": session_id,
                    "instance": instance,
                });
                if req == "applet_action" {
                    if !request["action"].is_object() {
                        self.pending_simple.pop();
                        return Self::error_reply(
                            api_id,
                            ErrorCode::InvalidRequest,
                            "applet_action requires an action object",
                        );
                    }
                    out["action"] = request["action"].clone();
                    out["state"] = request.get("state").cloned().unwrap_or(json!({}));
                    if let Some(key) = request["source_key"].as_str() {
                        out["source_key"] = json!(key);
                    }
                }
                vec![Outbound::Legacy(out)]
            }
            "set_session_env" => {
                let valid = request
                    .get("env")
                    .and_then(Value::as_object)
                    .is_some_and(|env| env.values().all(Value::is_string));
                if !valid {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "set_session_env requires an env object containing string values",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::OkOnDone));
                vec![Outbound::Legacy(json!({
                    "type": "set_session_env", "id": id, "env": request["env"].clone()
                }))]
            }
            "set_session_saved" => {
                let id = self.legacy_id();
                self.pending_simple.push((id, api_id, SimpleKind::OkOnDone));
                let mut save = json!({
                    "type": "set_session_saved",
                    "id": id,
                    "saved": request["saved"].as_bool().unwrap_or(true),
                });
                if let Some(label) = request["label"].as_str() {
                    save["label"] = json!(label);
                }
                vec![Outbound::Legacy(save)]
            }
            "rewind_undo" => {
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::OkOnHistory));
                vec![Outbound::Legacy(json!({"type": "rewind_undo", "id": id}))]
            }
            "cancel_soft_interrupts" => {
                let client_ids = match request.get("client_ids") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(ids)) if ids.iter().all(Value::is_string) => Some(
                        ids.iter()
                            .filter_map(|id| id.as_str().map(str::to_string))
                            .collect::<Vec<_>>(),
                    ),
                    Some(_) => {
                        return Self::error_reply(
                            api_id,
                            ErrorCode::InvalidRequest,
                            "`client_ids` must be an array of strings",
                        );
                    }
                };
                let id = self.legacy_id();
                match client_ids {
                    Some(client_ids) => {
                        // An older daemon ignores the filter and would clear
                        // the whole queue: refuse instead of over-cancelling.
                        if !self.soft_interrupt_ids_supported {
                            return Self::error_reply(
                                api_id,
                                ErrorCode::UnknownRequest,
                                "daemon does not advertise the soft_interrupt_ids capability",
                            );
                        }
                        self.pending_simple
                            .push((id, api_id, SimpleKind::SoftInterruptCancel));
                        vec![Outbound::Legacy(json!({
                            "type": "cancel_soft_interrupts",
                            "id": id,
                            "client_ids": client_ids,
                        }))]
                    }
                    None => {
                        self.pending_simple.push((id, api_id, SimpleKind::Ok));
                        vec![Outbound::Legacy(
                            json!({"type": "cancel_soft_interrupts", "id": id}),
                        )]
                    }
                }
            }
            "background_tool" => {
                let id = self.legacy_id();
                let kind = if self.soft_interrupt_ids_supported {
                    SimpleKind::BackgroundTool
                } else {
                    SimpleKind::Ok
                };
                self.pending_simple.push((id, api_id, kind));
                vec![Outbound::Legacy(
                    json!({"type": "background_tool", "id": id}),
                )]
            }
            "detach_session" => {
                let id = self.legacy_id();
                // Done is the release barrier. The daemon's initial Ack is
                // sent before it releases SDK callback ownership.
                self.pending_simple.push((id, api_id, SimpleKind::Detach));
                vec![Outbound::Legacy(
                    json!({"type": "prepare_disconnect", "id": id}),
                )]
            }
            "question_response" => {
                if !self.supports_user_questions {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "User questions are not enabled on this connection",
                    );
                }
                let Ok(rayucode_harness_api::ApiRequest::QuestionResponse {
                    session_id,
                    request_id,
                    response,
                }) = serde_json::from_value(request.clone())
                else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Invalid question response",
                    );
                };
                if self.session_id.as_deref() != Some(&session_id) {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Question belongs to another session",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::ToolControl));
                vec![Outbound::Legacy(json!({
                    "type": "question_response", "id": id,
                    "session_id": session_id, "request_id": request_id, "response": response,
                }))]
            }
            "set_permission_mode" => {
                let Ok(rayucode_harness_api::ApiRequest::SetPermissionMode { session_id, mode }) =
                    serde_json::from_value(request.clone())
                else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Invalid set_permission_mode request",
                    );
                };
                if session_id.is_empty() {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "session_id must not be empty",
                    );
                }
                if let Some((_, _, Some(target))) = &self.pending_attach_id
                    && self.session_id.is_none()
                    && session_id != *target
                {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::UnknownSession,
                        "request does not match the pending attachment",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple.push((
                    id,
                    api_id,
                    SimpleKind::SetPermissionMode { session_id, mode },
                ));
                vec![Outbound::Legacy(json!({
                    "type": "set_permission_mode",
                    "id": id,
                    "mode": mode,
                }))]
            }
            "permission_response" => {
                if !self.supports_permissions {
                    return vec![Outbound::Reply(ServerFrame::reply(
                        api_id,
                        ApiEvent::Error {
                            code: ErrorCode::InvalidRequest,
                            message: "permission prompts are not enabled on this connection \
                                      (set `supports_permissions: true` in `hello`)"
                                .into(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        },
                    ))];
                }
                let Ok(rayucode_harness_api::ApiRequest::PermissionResponse {
                    session_id,
                    request_id,
                    decision,
                }) = serde_json::from_value(request.clone())
                else {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Invalid permission response",
                    );
                };
                if self.session_id.as_deref() != Some(&session_id) {
                    return Self::error_reply(
                        api_id,
                        ErrorCode::InvalidRequest,
                        "Permission request belongs to another session",
                    );
                }
                let id = self.legacy_id();
                self.pending_simple
                    .push((id, api_id, SimpleKind::ToolControl));
                vec![Outbound::Legacy(json!({
                    "type": "permission_response",
                    "id": id,
                    "session_id": session_id,
                    "request_id": request_id,
                    "decision": decision,
                }))]
            }
            other => vec![Outbound::Reply(ServerFrame::reply(
                api_id,
                ApiEvent::Error {
                    code: ErrorCode::UnknownRequest,
                    message: format!("unknown request: {other}"),
                    detail_code: None,
                    model_code: None,
                    request_url: None,
                    retry_after_secs: None,
                    notice: None,
                },
            ))],
        }
    }

    /// Tool identity of a daemon `tool` history row, if it carries one.
    fn history_tool(message: &Value) -> Option<rayucode_harness_api::HistoryTool> {
        let data = &message["tool_data"];
        let id = data["id"].as_str().filter(|id| !id.is_empty())?;
        (message["role"] == "tool").then(|| rayucode_harness_api::HistoryTool {
            id: id.to_string(),
            name: data["name"].as_str().unwrap_or("").to_string(),
            input: data["input"].clone(),
        })
    }

    /// Infer a stable risk tier (`"safe"`, `"bounded"`, `"confirm"`, or `"catastrophic"`)
    /// when a legacy daemon wire `permission_request` does not carry an explicit one.
    fn infer_permission_risk_tier(tool_name: &str, input: &Value) -> Option<String> {
        let name = tool_name.strip_prefix("functions.").unwrap_or(tool_name);
        let tier = match name {
            "read"
            | "read_file"
            | "glob"
            | "grep"
            | "agentgrep"
            | "search_files"
            | "ls"
            | "list_files"
            | "read_excel"
            | "session_search"
            | "conversation_search"
            | "memory"
            | "todo" => "safe",
            "edit" | "multiedit" | "write" | "patch" | "apply_patch" | "notebook_edit"
            | "NotebookEdit" | "write_excel" | "create_powerpoint" | "save_template" => "bounded",
            "bash" | "shell" | "run_command" => {
                let Some(cmd) = input.get("command").and_then(Value::as_str) else {
                    return Some("confirm".into());
                };
                let trimmed = cmd.trim();
                let lower = trimmed.to_ascii_lowercase();
                let normalized_ws = lower.split_whitespace().collect::<Vec<_>>().join(" ");
                let is_catastrophic = [
                    "rm -rf /",
                    "rm -fr /",
                    "rm -rf ~",
                    "rm -fr ~",
                    "rm -rf $home",
                    "rm -fr $home",
                    "rm -rf /*",
                    "rm -fr /*",
                    "mkfs",
                    "wipefs",
                    "fdisk",
                    "parted",
                    ":(){ :|:& };:",
                    "chmod -r 777 /",
                    "chmod -r 000 /",
                    ">/dev/sd",
                    "> /dev/sd",
                    ">/dev/nvme",
                    "> /dev/nvme",
                    "of=/dev/sd",
                    "of=/dev/nvme",
                    "of=/dev/disk",
                ]
                .iter()
                .any(|needle| {
                    if *needle == "rm -rf /" || *needle == "rm -fr /" {
                        normalized_ws == *needle
                            || normalized_ws.ends_with(&format!(" {needle}"))
                            || normalized_ws.contains(&format!("{needle} "))
                            || normalized_ws.contains(&format!("{needle};"))
                            || normalized_ws.contains(&format!("{needle}&"))
                    } else {
                        normalized_ws.contains(needle) || lower.contains(needle)
                    }
                });
                let is_confirm = [
                    "rm ",
                    "rm\t",
                    "rmdir ",
                    "sudo ",
                    "doas ",
                    "dd ",
                    "shred ",
                    "truncate ",
                    "chmod -r",
                    "chown -r",
                    "git push --force",
                    "git push -f",
                    "git reset --hard",
                    "git clean",
                    "sh -c",
                    "bash -c",
                    "| sh",
                    "| bash",
                    ">/dev/",
                    "eval ",
                    "$(",
                    "`",
                    " -delete",
                    " -exec ",
                    " -execdir ",
                ]
                .iter()
                .any(|needle| lower.contains(needle));
                if is_catastrophic {
                    "catastrophic"
                } else if is_confirm {
                    "confirm"
                } else {
                    let has_shell_meta = trimmed.contains('>')
                        || trimmed.contains(';')
                        || trimmed.contains('&')
                        || trimmed.contains('|')
                        || trimmed.contains('\n')
                        || trimmed.contains('\r')
                        || trimmed.contains("$(")
                        || trimmed.contains('`');
                    let is_safe_prefix = [
                        "ls ",
                        "pwd ",
                        "cat ",
                        "head ",
                        "tail ",
                        "git status ",
                        "git diff ",
                        "git log ",
                        "rg ",
                        "grep ",
                        "find ",
                        "echo ",
                        "which ",
                        "cargo check ",
                        "cargo test ",
                        "npm test ",
                        "pnpm test ",
                        "pytest ",
                    ]
                    .iter()
                    .any(|prefix| lower == prefix.trim() || lower.starts_with(prefix));
                    if !has_shell_meta && is_safe_prefix {
                        "safe"
                    } else {
                        "bounded"
                    }
                }
            }
            _ => "confirm",
        };
        Some(tier.to_string())
    }

    fn attachment_recovery(event: &Value) -> Option<ServerFrame> {
        if event["messages"].as_array().is_none_or(Vec::is_empty)
            || event["activity"]["is_processing"].as_bool() == Some(true)
        {
            return None;
        }
        let directive = &event["reload_recovery"];
        let (continuation_message, reconnect_notice) = if let Some(message) =
            directive["continuation_message"].as_str()
        {
            (
                message.to_string(),
                directive["reconnect_notice"].as_str().map(str::to_string),
            )
        } else if event["was_interrupted"].as_bool() == Some(true) {
            // Compatibility with daemons predating reload_recovery. Keep in
            // sync with ReloadContext::interrupted_session_continuation_message.
            ("Your session was interrupted by a server reload while a tool was running. The tool was aborted and results may be incomplete. Continue exactly where you left off and do not ask the user what to do next.".to_string(), None)
        } else {
            return None;
        };
        if continuation_message.trim().is_empty() {
            return None;
        }
        Some(ServerFrame::event(ApiEvent::SessionRecovery {
            session_id: event["session_id"].as_str()?.to_string(),
            continuation_message,
            reconnect_notice,
        }))
    }

    fn applet_frame(session_id: &str, snapshot: &Value) -> Option<ServerFrame> {
        if session_id.is_empty() {
            return None;
        }
        // Missing means empty; malformed must not clear a valid snapshot.
        let snapshot = if snapshot.is_null() {
            rayucode_harness_api::rayucode_applet_types::AgentApplets::default()
        } else {
            serde_json::from_value(snapshot.clone()).ok()?
        };
        Some(ServerFrame::event(ApiEvent::AppletState {
            session_id: session_id.to_string(),
            snapshot,
        }))
    }

    fn side_panel_frame(session_id: &str, snapshot: &Value) -> Option<ServerFrame> {
        if session_id.is_empty() {
            return None;
        }
        // Missing history state means empty: native history omits empty panels.
        // Malformed snapshots must not clear a previously valid document.
        let snapshot = if snapshot.is_null() {
            rayucode_harness_api::SidePanelSnapshot::default()
        } else {
            serde_json::from_value(snapshot.clone()).ok()?
        };
        Some(ServerFrame::event(ApiEvent::SidePanelState {
            session_id: session_id.to_string(),
            snapshot,
        }))
    }

    fn file_changes_frame(session_id: &str, snapshot: &Value) -> Option<ServerFrame> {
        if snapshot.is_null() {
            return None;
        }
        let snapshot: rayucode_harness_api::FileChangesSnapshot =
            serde_json::from_value(snapshot.clone()).ok()?;
        let resolved_session_id = if !session_id.is_empty() {
            session_id.to_string()
        } else if !snapshot.session_id.is_empty() {
            snapshot.session_id.clone()
        } else {
            return None;
        };
        Some(ServerFrame::event(ApiEvent::FileChangesState {
            session_id: resolved_session_id,
            snapshot,
        }))
    }

    fn text_message_id(&mut self) -> String {
        if let Some(id) = &self.text_message_id {
            return id.clone();
        }
        let id = format!("text-{}", NEXT_TEXT_ID.fetch_add(1, Ordering::Relaxed));
        self.text_message_id = Some(id.clone());
        self.text_attempt.push((id.clone(), String::new(), false));
        id
    }

    fn finish_text(&mut self) -> Vec<ServerFrame> {
        self.finish_text_with_stop_reason(None)
    }

    fn finish_text_with_stop_reason(&mut self, stop_reason: Option<String>) -> Vec<ServerFrame> {
        let Some(id) = self.text_message_id.take() else {
            return vec![];
        };
        let Some((_, text, done)) = self.text_attempt.iter_mut().find(|(key, _, _)| key == &id)
        else {
            return vec![];
        };
        if text.is_empty() || *done {
            return vec![];
        }
        *done = true;
        vec![ServerFrame::event(ApiEvent::TextDone {
            session_id: self.session_id.clone().unwrap_or_default(),
            message_id: Some(id),
            stop_reason,
        })]
    }

    fn next_stream_seq(&self) -> u64 {
        self.stream_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn stamp_stream_frames(&self, frames: &mut [ServerFrame], turn_id: Option<&str>) {
        for frame in frames {
            if frame.reply_to.is_none() {
                if frame.seq.is_none() {
                    frame.seq = Some(self.next_stream_seq());
                }
                if frame.turn_id.is_none() {
                    frame.turn_id = turn_id.map(str::to_string);
                }
            }
        }
    }

    fn replace_text_suffix(&mut self, old_text: &str, new_text: &str) -> Vec<ServerFrame> {
        if old_text.is_empty() {
            return vec![];
        }
        // Citation annotations arrive at output_item.done, immediately before
        // TextDone. Correct only the active message, never redistribute text
        // across earlier messages using their pre-correction byte lengths.
        let Some(id) = self.text_message_id.as_ref() else {
            return vec![];
        };
        let Some((_, text, _)) = self.text_attempt.iter_mut().find(|(key, _, _)| key == id) else {
            return vec![];
        };
        let Some(prefix) = text.strip_suffix(old_text) else {
            return vec![];
        };
        if old_text == new_text {
            return vec![];
        }
        let prefix_len = prefix.len();
        text.truncate(prefix_len);
        text.push_str(new_text);
        vec![ServerFrame::event(ApiEvent::TextReplace {
            session_id: self.session_id.clone().unwrap_or_default(),
            message_id: Some(id.clone()),
            text: text.clone(),
        })]
    }

    fn replace_text(&mut self, replacement: &str) -> Vec<ServerFrame> {
        // Legacy replacements cover the entire provider response, including
        // text messages already closed by output_item.done. Distribute the
        // replacement over those boundaries, retracting truncated messages.
        if self.text_attempt.is_empty() && !replacement.is_empty() {
            self.text_message_id();
        }
        let count = self.text_attempt.len();
        let mut remaining = replacement;
        let mut frames = Vec::new();
        for (index, (id, text, done)) in self.text_attempt.iter_mut().enumerate() {
            let mut len = if index + 1 == count {
                remaining.len()
            } else {
                text.len().min(remaining.len())
            };
            while !remaining.is_char_boundary(len) {
                len -= 1;
            }
            let next = &remaining[..len];
            remaining = &remaining[len..];
            if text != next {
                *text = next.to_string();
                frames.push(ServerFrame::event(ApiEvent::TextReplace {
                    session_id: self.session_id.clone().unwrap_or_default(),
                    message_id: Some(id.clone()),
                    text: text.clone(),
                }));
            }
            // Wrapped-tool recovery can restore a suffix after MessageEnd,
            // including text that was empty (and therefore never framed) at
            // its original boundary. Complete it without duplicating markers
            // for previously completed messages corrected in place.
            if !text.is_empty()
                && !*done
                && (self.text_response_ended || self.text_message_id.as_ref() != Some(id))
            {
                *done = true;
                frames.push(ServerFrame::event(ApiEvent::TextDone {
                    session_id: self.session_id.clone().unwrap_or_default(),
                    message_id: Some(id.clone()),
                    stop_reason: None,
                }));
            }
        }
        if self.text_response_ended {
            self.text_message_id = None;
        }
        frames
    }

    /// Translate one legacy server event (raw JSON) into API frames.
    /// Translate a legacy daemon event while taking ownership of large opaque
    /// fields (such as `runtime_command_result.data`) instead of deep-cloning
    /// megabyte `serde_json::Value` trees.
    pub fn legacy_event_to_api_mut(&mut self, event: &mut Value) -> Vec<ServerFrame> {
        if event.get("type").and_then(Value::as_str) == Some("runtime_command_result") {
            let legacy_id = event["id"].as_u64().unwrap_or(0);
            let (api_id, is_global) =
                if let Some(api_id) = self.take_simple(legacy_id, SimpleKind::RuntimeCommand) {
                    (api_id, false)
                } else if let Some(api_id) =
                    self.take_simple(legacy_id, SimpleKind::GlobalRuntimeCommand)
                {
                    (api_id, true)
                } else {
                    return vec![];
                };
            let Ok(command) = serde_json::from_value(event["command"].take()) else {
                return vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: "Invalid runtime command response".into(),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    },
                )];
            };
            let data = event["data"].take();
            let message = event["message"].as_str().unwrap_or("").into();
            return vec![ServerFrame::reply(
                api_id,
                ApiEvent::RuntimeCommandResult {
                    session_id: if is_global {
                        String::new()
                    } else {
                        self.session_id.clone().unwrap_or_default()
                    },
                    command,
                    data,
                    message,
                },
            )];
        }
        self.legacy_event_to_api(event)
    }

    pub fn legacy_event_to_api(&mut self, event: &Value) -> Vec<ServerFrame> {
        let mut active_turn_id = self.turn_fence.active_turn_id();
        let mut frames = match event["type"].as_str().unwrap_or("") {
            "turn_state" => {
                if self.turn_fence.state(event) {
                    self.observed_turn_active = self.turn_fence.active();
                    self.activity_version += 1;
                }
                vec![]
            }
            "turn_started" => {
                if self.turn_fence.start(&event["identity"]) {
                    self.observed_turn_active = true;
                    self.activity_version += 1;
                }
                vec![]
            }
            "turn_event" => {
                if !self.turn_fence.accepts(&event["identity"])
                    && !(event["event"]["type"] == "interrupted"
                        && self.turn_fence.is_latest(&event["identity"]))
                {
                    return vec![];
                }
                if let Some(id) = event["identity"]["turn_id"].as_u64() {
                    active_turn_id = Some(id.to_string());
                } else if let Some(id) = event["identity"]["turn_id"].as_str() {
                    active_turn_id = Some(id.to_string());
                }
                let payload = &event["event"];
                if matches!(
                    payload["type"].as_str(),
                    Some("turn_event" | "turn_started" | "turn_state")
                ) {
                    return vec![];
                }
                let frames = self.legacy_event_to_api_inner(payload);
                if matches!(payload["type"].as_str(), Some("done" | "error")) {
                    self.turn_fence.complete();
                }
                frames
            }
            "done" | "error" if self.turn_fence.scoped() => {
                // Control response handlers still need their legacy terminal.
                let id = event["id"].as_u64().unwrap_or(0);
                if self.pending_message_id == Some(id) {
                    if !self.turn_fence.active() {
                        return self.legacy_event_to_api_inner(event);
                    }
                    if event["type"] == "error" {
                        self.pending_message_id = None;
                        let message = event["message"].as_str().unwrap_or("").to_string();
                        let code = crate::capabilities::classify_daemon_error(
                            &message,
                            ErrorCode::Internal,
                        );
                        let retry_after_secs = event["retry_after_secs"].as_u64();
                        let notice = self.pending_turn_notice.take();
                        let mut err_frames = vec![ServerFrame::event(
                            api_error_from_daemon_message(code, message, retry_after_secs, notice),
                        )];
                        self.stamp_stream_frames(&mut err_frames, active_turn_id.as_deref());
                        return err_frames;
                    }
                }
                if event["type"] == "error"
                    && let Some(index) = self
                        .pending_simple
                        .iter()
                        .position(|(pending_id, _, _)| *pending_id == id)
                {
                    let (_, api_id, _) = self.pending_simple.remove(index);
                    self.pending_control_done_ids.remove(&id);
                    self.pending_activity_snapshots.remove(&id);
                    let message = event["message"].as_str().unwrap_or("").to_string();
                    let code =
                        crate::capabilities::classify_daemon_error(&message, ErrorCode::Internal);
                    let retry_after_secs = event["retry_after_secs"].as_u64();
                    return vec![ServerFrame::reply(
                        api_id,
                        api_error_from_daemon_message(code, message, retry_after_secs, None),
                    )];
                }
                if self.pending_control_done_ids.contains(&id)
                    || self.pending_simple.iter().any(|(pending_id, _, kind)| {
                        *pending_id == id
                            && matches!(kind, SimpleKind::OkOnDone | SimpleKind::Clear)
                    })
                    || self
                        .pending_fork_id
                        .is_some_and(|(legacy_id, _)| legacy_id == id)
                    || self
                        .pending_no_reply_message_id
                        .is_some_and(|(legacy_id, _)| legacy_id == id)
                    || self.pending_attach_subscribe_id == Some(id)
                    || self
                        .pending_attach_id
                        .as_ref()
                        .is_some_and(|(state_id, _, _)| *state_id == id)
                {
                    let active = self.observed_turn_active;
                    let frames = self.legacy_event_to_api_inner(event);
                    self.observed_turn_active = active;
                    frames
                } else {
                    vec![]
                }
            }
            "interrupted"
            | "text_delta"
            | "text_replace"
            | "text_suffix_replace"
            | "reasoning_delta"
            | "reasoning_done"
            | "tool_start"
            | "tool_input"
            | "tool_exec"
            | "tool_done"
            | "connection_phase"
            | "status_detail"
                if self.turn_fence.scoped() =>
            {
                vec![]
            }
            "state" if self.turn_fence.scoped() => {
                let mut snapshot = event.clone();
                snapshot["is_processing"] = Value::Bool(self.turn_fence.active());
                self.legacy_event_to_api_inner(&snapshot)
            }
            _ => self.legacy_event_to_api_inner(event),
        };
        self.stamp_stream_frames(&mut frames, active_turn_id.as_deref());
        frames
    }

    fn legacy_event_to_api_inner(&mut self, event: &Value) -> Vec<ServerFrame> {
        let history_activity = if self.turn_fence.scoped() {
            Some(self.turn_fence.active())
        } else {
            event["activity"]["is_processing"].as_bool()
        };
        let kind = event["type"].as_str().unwrap_or("");
        if kind == "runtime_command_result" {
            let legacy_id = event["id"].as_u64().unwrap_or(0);
            let (api_id, is_global) =
                if let Some(api_id) = self.take_simple(legacy_id, SimpleKind::RuntimeCommand) {
                    (api_id, false)
                } else if let Some(api_id) =
                    self.take_simple(legacy_id, SimpleKind::GlobalRuntimeCommand)
                {
                    (api_id, true)
                } else {
                    return vec![];
                };
            let Ok(command) = serde_json::from_value(event["command"].clone()) else {
                return vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: "Invalid runtime command response".into(),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    },
                )];
            };
            return vec![ServerFrame::reply(
                api_id,
                ApiEvent::RuntimeCommandResult {
                    session_id: if is_global {
                        String::new()
                    } else {
                        self.session_id.clone().unwrap_or_default()
                    },
                    command,
                    data: event["data"].clone(),
                    message: event["message"].as_str().unwrap_or("").into(),
                },
            )];
        }
        // Filter stale owner callbacks before updating any turn/text state.
        if kind == "tool_call"
            && (self.session_id.is_none()
                || event["session_id"].as_str() != self.session_id.as_deref())
        {
            return vec![];
        }
        let session = |state: &Self| state.session_id.clone().unwrap_or_default();
        if self.text_response_ended
            && matches!(
                kind,
                "text_delta" | "reasoning_delta" | "tool_start" | "tool_exec" | "tool_call"
            )
        {
            // A new response or execution commits the previous provider
            // attempt. Do not retract it if the next response retries before
            // producing any text (reasoning/tool output is replay-visible too).
            self.text_attempt.clear();
            self.text_response_ended = false;
        }
        if matches!(
            kind,
            "text_delta" | "reasoning_delta" | "tool_start" | "tool_exec" | "tool_call"
        ) || (kind == "connection_phase"
            && event["phase"].as_str().is_some_and(|phase| {
                matches!(
                    phase,
                    "authenticating"
                        | "connecting"
                        | "sending request"
                        | "waiting for response"
                        | "streaming"
                ) || phase.starts_with("retrying (")
            }))
        {
            self.observed_turn_active = true;
            self.activity_version += 1;
        }
        let mut frames = match kind {
            "tools" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::Tools) else {
                    return vec![];
                };
                let reply = match serde_json::from_value(event["tools"].clone()) {
                    Ok(tools) => ApiEvent::Tools {
                        session_id: session(self),
                        tools,
                    },
                    Err(error) => ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: format!("invalid daemon tools response: {error}"),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    },
                };
                vec![ServerFrame::reply(api_id, reply)]
            }
            "question_request" | "question_closed" => {
                if !self.supports_user_questions
                    || event["session_id"].as_str() != self.session_id.as_deref()
                {
                    return vec![];
                }
                let mut payload = event.clone();
                payload["ev"] = json!(kind);
                serde_json::from_value::<ApiEvent>(payload)
                    .ok()
                    .map(ServerFrame::event)
                    .into_iter()
                    .collect()
            }
            "permission_request" => {
                if !self.supports_permissions
                    || event["session_id"].as_str() != self.session_id.as_deref()
                {
                    return vec![];
                }
                let (Some(session_id), Some(request_id), Some(tool_name), Some(description)) = (
                    event["session_id"].as_str(),
                    event["request_id"].as_str(),
                    event["tool_name"].as_str(),
                    event["description"].as_str(),
                ) else {
                    return vec![];
                };
                let risk_tier = event["risk_tier"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| Self::infer_permission_risk_tier(tool_name, &event["input"]));
                vec![ServerFrame::event(ApiEvent::PermissionRequest {
                    session_id: session_id.to_string(),
                    request_id: request_id.to_string(),
                    tool_name: tool_name.to_string(),
                    description: description.to_string(),
                    risk_tier,
                })]
            }
            "permission_mode_changed" => {
                let Some(mode) = serde_json::from_value::<rayucode_harness_api::PermissionMode>(
                    event["mode"].clone(),
                )
                .ok() else {
                    return vec![];
                };
                let session_id = event["session_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| session(self));
                let matches_current = self.session_id.as_deref() == Some(session_id.as_str());
                let matches_pending_attach = matches!(
                    &self.pending_attach_id,
                    Some((_, _, Some(target))) if target == &session_id
                );
                if session_id.is_empty() || (!matches_current && !matches_pending_attach) {
                    return vec![];
                }
                self.permission_mode_frame(session_id, mode)
            }
            "tool_call" => {
                // A custom call is an execution request, not a tool-start update.
                // Do not manufacture empty identifiers from malformed events.
                let (Some(call_id), Some(name), Some(input), Some(session_id)) = (
                    event["call_id"].as_str(),
                    event["name"].as_str(),
                    event.get("input"),
                    event["session_id"].as_str(),
                ) else {
                    return vec![];
                };
                // The callback owner may have switched attachments since this
                // event was queued. Never run another session's input using
                // the newly attached session's handler.
                if self.session_id.as_deref() != Some(session_id) {
                    return vec![];
                }
                vec![ServerFrame::event(ApiEvent::ToolCall {
                    session_id: session_id.to_string(),
                    call_id: call_id.to_string(),
                    name: name.to_string(),
                    input: input.clone(),
                })]
            }

            "session" => {
                let session_id = event["session_id"].as_str().unwrap_or("").to_string();
                // `session` is a broadcast lifecycle notification for other live
                // sessions, EXCEPT when this connection has an in-flight `clear`
                // rotation (`SimpleKind::Clear`), where the daemon allocates a
                // fresh session id and binds this connection to it before `done`.
                if !session_id.is_empty()
                    && self
                        .pending_simple
                        .iter()
                        .any(|(_, _, kind)| *kind == SimpleKind::Clear)
                {
                    self.session_id = Some(session_id.clone());
                    if !self.known_sessions.contains(&session_id) {
                        self.known_sessions.push(session_id.clone());
                    }
                    self.turn_fence.reset_for_session(&session_id);
                }
                vec![ServerFrame::event(ApiEvent::SessionStatus {
                    session_id,
                    status: "attached".into(),
                    pending_soft_interrupts: None,
                })]
            }
            "state" => {
                let session_id = event["session_id"].as_str().unwrap_or("").to_string();
                let id = event["id"].as_u64().unwrap_or(0);
                if let Some((state_id, api_id, requested_session)) = &self.pending_attach_id
                    && *state_id == id
                    && requested_session
                        .as_deref()
                        .is_none_or(|requested| requested == session_id)
                {
                    let api_id = *api_id;
                    self.pending_attach_id = None;
                    self.pending_attach_subscribe_id = None;
                    // `state` snapshots can also be broadcast for other live
                    // sessions. Only the reply correlated with this connection's
                    // attach request establishes its identity. Otherwise opening
                    // a second panel can retarget the first panel's bridge and
                    // make its next command fail with a wrong-session error.
                    if !session_id.is_empty() {
                        if self
                            .session_id
                            .as_ref()
                            .is_some_and(|old| old != &session_id)
                        {
                            self.available_models.clear();
                            self.available_routes.clear();
                            self.current_model = None;
                            self.current_provider = None;
                            self.current_effort = None;
                            self.current_credential = None;
                            self.current_account = None;
                            self.model_catalog_loaded = false;
                        }
                        if self.session_id.as_deref() != Some(&session_id) {
                            self.text_message_id = None;
                            self.text_attempt.clear();
                            self.stream_seq.store(0, Ordering::Relaxed);
                        }
                        self.session_id = Some(session_id.clone());
                    }
                    let fresh_activity =
                        self.pending_activity_snapshots.remove(&id) == Some(self.activity_version);
                    if fresh_activity {
                        self.observed_turn_active =
                            event["is_processing"].as_bool().unwrap_or(false);
                    }
                    let metadata = Self::resolve_session_metadata(&session_id);
                    // New sessions persist nothing until the first prompt.
                    let working_dir = metadata
                        .as_ref()
                        .and_then(|metadata| metadata.working_dir.clone())
                        .or_else(|| self.pending_create_dir.take())
                        .or_else(|| self.session_dirs.get(&session_id).cloned());
                    self.pending_create_dir = None;
                    if let Some(dir) = &working_dir
                        && !session_id.is_empty()
                    {
                        self.session_dirs
                            .entry(session_id.clone())
                            .or_insert_with(|| dir.clone());
                    }
                    let active_products = self.active_products_for(&session_id);
                    let mut frames = vec![ServerFrame::reply(
                        api_id,
                        ApiEvent::Attached {
                            session: SessionInfo {
                                user_connected: self.user_connected_sessions.contains(&session_id)
                                    || !active_products.is_empty(),
                                active_products,
                                edit_stats: None,
                                parent_session_id: None,
                                agent_label: None,
                                swarm_status: None,
                                transcript_bytes: Self::transcript_bytes(&session_id),
                                saved: metadata.as_ref().is_some_and(|value| value.saved),
                                updated_at_ms: metadata
                                    .as_ref()
                                    .and_then(|value| value.updated_at_ms)
                                    .or_else(|| {
                                        Self::session_modified_ms(&session_id)
                                            .map(|value| value as i64)
                                    }),
                                last_active_at_ms: metadata
                                    .as_ref()
                                    .and_then(|value| value.last_active_at_ms),
                                session_id: session_id.clone(),
                                working_dir,
                                title: metadata
                                    .as_ref()
                                    .and_then(PersistedSessionMetadata::display_title),
                                status: if event["is_processing"].as_bool().unwrap_or(false) {
                                    "processing".into()
                                } else {
                                    "idle".into()
                                },
                                archived: false,
                                archived_at_ms: None,
                                save_label: metadata
                                    .as_ref()
                                    .and_then(PersistedSessionMetadata::save_label),
                                source:
                                    rayucode_base::import::discovery::infer_imported_session_source(
                                        &session_id,
                                    )
                                    .map(|(src, _)| src.to_string()),
                                external_session_id:
                                    rayucode_base::import::discovery::infer_imported_session_source(
                                        &session_id,
                                    )
                                    .map(|(_, ext_id)| ext_id),
                                external_path: None,
                                external_project_name: None,
                                imported:
                                    rayucode_base::import::discovery::infer_imported_session_source(
                                        &session_id,
                                    )
                                    .is_some(),
                                sync_stale: false,
                            },
                        },
                    )];
                    if let Some(snapshot) = event.get("side_panel") {
                        frames.extend(Self::side_panel_frame(&session_id, snapshot));
                    }
                    if let Some(snapshot) = event.get("applets") {
                        frames.extend(Self::applet_frame(&session_id, snapshot));
                    }
                    if let Some(snapshot) = event.get("file_changes") {
                        frames.extend(Self::file_changes_frame(&session_id, snapshot));
                    }
                    if fresh_activity {
                        frames.push(ServerFrame::event(ApiEvent::SessionStatus {
                            session_id,
                            status: if self.observed_turn_active {
                                "running"
                            } else {
                                "idle"
                            }
                            .into(),
                            pending_soft_interrupts: event["pending_soft_interrupts"]
                                .as_u64()
                                .map(|count| count as u32),
                        }));
                    }
                    frames
                } else {
                    vec![]
                }
            }
            "peer_user_message" => {
                let content = event["content"].as_str().unwrap_or("").to_string();
                let product = event["product"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if content.trim().is_empty() {
                    vec![]
                } else {
                    self.observed_turn_active = true;
                    vec![ServerFrame::event(ApiEvent::PeerUserMessage {
                        session_id: session(self),
                        content,
                        product,
                    })]
                }
            }
            "text_delta" => {
                let text = event["text"].as_str().unwrap_or("").to_string();
                let message_id = if text.is_empty() {
                    self.text_message_id.clone()
                } else {
                    let id = self.text_message_id();
                    if let Some((_, buf, _)) = self.text_attempt.last_mut() {
                        buf.push_str(&text);
                    }
                    Some(id)
                };
                vec![ServerFrame::event(ApiEvent::TextDelta {
                    session_id: session(self),
                    text,
                    message_id,
                })]
            }
            "kv_cache_request" => {
                // Sent unconditionally immediately before complete_split, so
                // this is an actual provider-request boundary, not a status
                // heuristic. Late post-processing replacements precede it.
                let frames = self.finish_text();
                self.text_attempt.clear();
                self.text_response_ended = false;
                frames
            }
            "text_done" => {
                let stop_reason = event["stop_reason"].as_str().map(str::to_string);
                self.finish_text_with_stop_reason(stop_reason)
            }
            "message_end" => {
                let stop_reason = event["stop_reason"].as_str().map(str::to_string);
                let frames = self.finish_text_with_stop_reason(stop_reason);
                // Post-processing can still replace wrapped-tool text after
                // MessageEnd. Retain it until the next response's first delta.
                self.text_response_ended = true;
                frames
            }
            "text_replace" => self.replace_text(event["text"].as_str().unwrap_or("")),
            "text_suffix_replace" => {
                match (event["old_text"].as_str(), event["new_text"].as_str()) {
                    (Some(old_text), Some(new_text)) => {
                        self.replace_text_suffix(old_text, new_text)
                    }
                    _ => vec![],
                }
            }
            "retry_rollback" => {
                let frames = self.replace_text("");
                self.text_message_id = None;
                self.text_attempt.clear();
                frames
            }
            "reasoning_delta" => vec![ServerFrame::event(ApiEvent::ReasoningDelta {
                session_id: session(self),
                text: event["text"].as_str().unwrap_or("").to_string(),
            })],
            "reasoning_done" => vec![ServerFrame::event(ApiEvent::ReasoningDone {
                session_id: session(self),
                duration_secs: event["duration_secs"].as_f64(),
            })],
            "connection_phase" => vec![ServerFrame::event(ApiEvent::ConnectionPhase {
                session_id: session(self),
                phase: event["phase"].as_str().unwrap_or("connecting").to_string(),
            })],
            // Argument streaming is not an assistant-message boundary.
            "tool_start" => vec![ServerFrame::event(ApiEvent::ToolStart {
                session_id: session(self),
                call_id: event["id"].as_str().unwrap_or("").to_string(),
                name: event["name"].as_str().unwrap_or("").to_string(),
            })],
            "tool_input" => vec![ServerFrame::event(ApiEvent::ToolInputDelta {
                session_id: session(self),
                call_id: event["id"].as_str().unwrap_or("").to_string(),
                delta: event["delta"].as_str().unwrap_or("").to_string(),
            })],
            "tool_exec" => {
                let mut frames = self.finish_text();
                frames.push(ServerFrame::event(ApiEvent::ToolExec {
                    session_id: session(self),
                    call_id: event["id"].as_str().unwrap_or("").to_string(),
                    name: event["name"].as_str().unwrap_or("").to_string(),
                }));
                frames
            }
            "tool_done" => vec![ServerFrame::event(ApiEvent::ToolDone {
                session_id: session(self),
                call_id: event["id"].as_str().unwrap_or("").to_string(),
                name: event["name"].as_str().unwrap_or("").to_string(),
                output: event["output"].as_str().unwrap_or("").to_string(),
                error: event["error"].as_str().map(str::to_string),
                duration_ms: event["tool_duration_ms"]
                    .as_u64()
                    .or_else(|| event["duration_ms"].as_u64()),
            })],
            "side_panel_state" => {
                let session_id = event["session_id"].as_str().or(self.session_id.as_deref());
                match (session_id, event.get("snapshot")) {
                    (Some(session_id), Some(snapshot)) if !snapshot.is_null() => {
                        Self::side_panel_frame(session_id, snapshot)
                            .into_iter()
                            .collect()
                    }
                    _ => vec![],
                }
            }
            "applet_state" => {
                let session_id = event["session_id"].as_str().or(self.session_id.as_deref());
                match (session_id, event.get("snapshot")) {
                    (Some(session_id), Some(snapshot)) if !snapshot.is_null() => {
                        Self::applet_frame(session_id, snapshot)
                            .into_iter()
                            .collect()
                    }
                    _ => vec![],
                }
            }
            // The daemon sends `todos` on attach and whenever the attached
            // session's list is saved, including saves made outside this
            // client's turn (swarm lane mirroring, plan sync). Forward it as
            // the same `todo_state` snapshot `get_todo_state` returns, so
            // bridge clients stay as current as the TUI.
            "todos" => {
                let session_id = event["session_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .or(self.session_id.as_deref());
                match session_id.map(|id| (id, Self::todo_home(id))) {
                    Some((session_id, Ok(home))) => vec![ServerFrame::event(ApiEvent::TodoState {
                        session_id: session_id.to_string(),
                        state: rayucode_todo_policy::store::load_snapshot(&home, session_id),
                    })],
                    _ => vec![],
                }
            }
            "file_changes_state" => {
                let take_pending_file_changes = |state: &mut Self| {
                    event["id"]
                        .as_u64()
                        .and_then(|id| state.take_simple(id, SimpleKind::FileChanges))
                        .or_else(|| {
                            let index = state
                                .pending_simple
                                .iter()
                                .position(|(_, _, kind)| *kind == SimpleKind::FileChanges)?;
                            Some(state.pending_simple.remove(index).1)
                        })
                };
                let snapshot = match serde_json::from_value::<
                    rayucode_harness_api::FileChangesSnapshot,
                >(event["snapshot"].clone())
                {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        return match take_pending_file_changes(self) {
                            Some(api_id) => vec![ServerFrame::reply(
                                api_id,
                                ApiEvent::Error {
                                    code: ErrorCode::Internal,
                                    message: format!(
                                        "invalid daemon file_changes_state response: {error}"
                                    ),
                                    detail_code: None,
                                    model_code: None,
                                    request_url: None,
                                    retry_after_secs: None,
                                    notice: None,
                                },
                            )],
                            None => vec![],
                        };
                    }
                };
                let session_id = event["session_id"]
                    .as_str()
                    .filter(|sid| !sid.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        (!snapshot.session_id.is_empty()).then(|| snapshot.session_id.clone())
                    })
                    .unwrap_or_else(|| session(self));
                if let Some(attached) = self.session_id.as_deref()
                    && !session_id.is_empty()
                    && session_id != attached
                {
                    return vec![];
                }
                let api_event = ApiEvent::FileChangesState {
                    session_id,
                    snapshot,
                };
                match take_pending_file_changes(self) {
                    Some(api_id) => vec![ServerFrame::reply(api_id, api_event)],
                    None => vec![ServerFrame::event(api_event)],
                }
            }
            "file_change_diff" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::FileChangeDiff) else {
                    return vec![];
                };
                let reply = match serde_json::from_value(event["diff"].clone()) {
                    Ok(diff) => ApiEvent::FileChangeDiff {
                        session_id: session(self),
                        diff,
                    },
                    Err(error) => ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: format!("invalid daemon file_change_diff response: {error}"),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    },
                };
                vec![ServerFrame::reply(api_id, reply)]
            }
            "file_change_action_result" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::FileChangeAction) else {
                    return vec![];
                };
                let reply = match serde_json::from_value(event["response"].clone()) {
                    Ok(response) => ApiEvent::FileChangeActionResult {
                        session_id: session(self),
                        response,
                    },
                    Err(error) => ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: format!(
                            "invalid daemon file_change_action_result response: {error}"
                        ),
                        detail_code: None,
                        model_code: None,
                        request_url: None,
                        retry_after_secs: None,
                        notice: None,
                    },
                };
                vec![ServerFrame::reply(api_id, reply)]
            }
            "side_pane_images" => vec![ServerFrame::event(ApiEvent::SidePaneImages {
                session_id: event["session_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| session(self)),
                images: serde_json::from_value(event["images"].clone()).unwrap_or_default(),
            })],
            "tokens" => vec![ServerFrame::event(ApiEvent::TokenUsage {
                session_id: session(self),
                input: event["input"].as_u64().unwrap_or(0),
                output: event["output"].as_u64().unwrap_or(0),
                cache_read_input: event["cache_read_input"].as_u64(),
                cache_creation_input: event["cache_creation_input"].as_u64(),
                effective_budget: event["effective_budget"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok()),
            })],
            "rayu_credits" => {
                let Some(credits) = event["credits"]
                    .as_f64()
                    .filter(|value| value.is_finite() && *value >= 0.0)
                else {
                    return vec![];
                };
                let turn_credits = event["turn_credits"]
                    .as_f64()
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(credits);
                vec![ServerFrame::event(ApiEvent::RayuCredits {
                    session_id: session(self),
                    credits,
                    turn_credits,
                    billable_tokens: event["billable_tokens"].as_u64(),
                    tokens_per_credit: event["tokens_per_credit"].as_u64(),
                })]
            }
            "model_fallback" => {
                let requested_model = event["requested_model"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let served_model = event["served_model"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if requested_model.is_empty() || served_model.is_empty() {
                    return vec![];
                }
                let served_model_label = event["served_model_label"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let reason = event["reason"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let message = event["message"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        rayucode_harness_api::format_model_fallback_notice(
                            &requested_model,
                            &served_model,
                            served_model_label.as_deref(),
                        )
                    });
                vec![ServerFrame::event(ApiEvent::ModelFallback {
                    session_id: session(self),
                    requested_model,
                    served_model,
                    served_model_label,
                    reason,
                    message,
                })]
            }
            "kv_cache_miss" => vec![ServerFrame::event(ApiEvent::KvCacheMiss {
                session_id: session(self),
                reason: event["reason"].as_str().unwrap_or("unknown").to_string(),
                harness_caused: event["harness_caused"].as_bool().unwrap_or(false),
                missed_tokens: event["missed_tokens"].as_u64().unwrap_or(0),
                expected_tokens: event["expected_tokens"].as_u64().unwrap_or(0),
                read_tokens: event["read_tokens"].as_u64().unwrap_or(0),
                documented_cause: event["documented_cause"].as_str().map(str::to_string),
                message: event["message"]
                    .as_str()
                    .unwrap_or("KV cache miss")
                    .to_string(),
            })],
            "done" => {
                let id = event["id"].as_u64().unwrap_or(0);
                if let Some(api_id) = self
                    .take_simple(id, SimpleKind::OkOnDone)
                    .or_else(|| self.take_simple(id, SimpleKind::Clear))
                {
                    self.pending_control_done_ids.remove(&id);
                    return vec![ServerFrame::reply(api_id, ApiEvent::Ok)];
                }
                if let Some(api_id) = self.take_simple(id, SimpleKind::Detach) {
                    self.pending_control_done_ids.remove(&id);
                    self.session_id = None;
                    self.turn_fence.reset_for_session("");
                    self.turn_stop_reported = false;
                    self.pending_turn_notice = None;
                    self.observed_turn_active = false;
                    self.text_message_id = None;
                    self.text_attempt.clear();
                    return vec![ServerFrame::reply(api_id, ApiEvent::Ok)];
                }
                // Subscribe and controls also emit `done`. Exclude their ids,
                // but retain session-scoped completions fanned out by another
                // attachment or a server-initiated turn (whose id is zero).
                let completed_message = self.pending_message_id == Some(id);
                let completed_idle_interrupt = self.pending_soft_interrupt_ids.contains(&id);
                let control_done = self.pending_control_done_ids.remove(&id);
                let observed_done =
                    self.observed_turn_active && !control_done && self.session_id.is_some();
                if completed_message || completed_idle_interrupt || observed_done {
                    self.observed_turn_active = false;
                    self.turn_stop_reported = false;
                    self.pending_turn_notice = None;
                    self.activity_version += 1;
                    self.pending_message_id = None;
                    // Any other retained soft interrupts were queued into the
                    // turn which just ended. Their ids will not emit `done`.
                    self.pending_soft_interrupt_ids.clear();
                    let mut frames = self.finish_text();
                    self.text_attempt.clear();
                    frames.push(ServerFrame::event(ApiEvent::TurnDone {
                        session_id: session(self),
                        pending_soft_interrupts: self.pending_soft_interrupts_at_done.take(),
                    }));
                    frames
                } else {
                    vec![]
                }
            }
            "turn_stopped" | "provider_guardrail" => {
                if self.session_id.is_none() || self.turn_stop_reported {
                    return vec![];
                }
                self.turn_stop_reported = true;
                self.observed_turn_active = true;
                let message = event["message"]
                    .as_str()
                    .unwrap_or("The turn stopped unexpectedly.")
                    .to_string();
                let reason = if kind == "provider_guardrail" {
                    rayucode_harness_api::TurnStopReason::ProviderGuardrail
                } else {
                    serde_json::from_value(event["reason"].clone())
                        .unwrap_or(rayucode_harness_api::TurnStopReason::Unknown)
                };
                let notice = event
                    .get("notice")
                    .and_then(|value| {
                        serde_json::from_value::<rayucode_harness_api::TurnNotice>(value.clone())
                            .ok()
                    })
                    .or_else(|| rayucode_base::rayu::extract_turn_notice_from_text(&message))
                    .map(Box::new);
                let reason = if reason == rayucode_harness_api::TurnStopReason::Failure
                    && notice.as_deref().is_some_and(|n| {
                        n.severity == rayucode_harness_api::TurnNoticeSeverity::Limit
                    })
                {
                    rayucode_harness_api::TurnStopReason::LimitReached
                } else {
                    reason
                };
                self.pending_turn_notice = notice.clone();
                vec![ServerFrame::event(ApiEvent::TurnStopped {
                    session_id: session(self),
                    reason,
                    message,
                    provider_stop_reason: event["provider_stop_reason"]
                        .as_str()
                        .or_else(|| event["stop_reason"].as_str())
                        .map(str::to_string),
                    notice,
                })]
            }
            "interrupted" => {
                self.activity_version += 1;
                self.pending_turn_notice = None;
                let mut frames = vec![];
                // Older runtimes may only emit Interrupted. An idle cancel is
                // not an abnormal turn, and a late notice after Done is not a
                // second stop. Keep observed activity until Done for observers.
                if !self.turn_stop_reported
                    && (self.observed_turn_active || self.pending_message_id.is_some())
                {
                    self.turn_stop_reported = true;
                    frames.push(ServerFrame::event(ApiEvent::TurnStopped {
                        session_id: session(self),
                        reason: rayucode_harness_api::TurnStopReason::Interrupted,
                        message: "The turn was interrupted by a cancellation request.".into(),
                        provider_stop_reason: None,
                        notice: None,
                    }));
                }
                frames.push(ServerFrame::event(ApiEvent::SessionStatus {
                    session_id: session(self),
                    status: "cancelled".into(),
                    pending_soft_interrupts: None,
                }));
                frames
            }
            "wake_requested" => vec![ServerFrame::event(ApiEvent::WakeRequested {
                session_id: event["session_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| session(self)),
                reason: event["reason"].as_str().unwrap_or("").to_string(),
                notification: event["notification"].as_str().unwrap_or("").to_string(),
            })],
            "context_message_added" => {
                let id = event["id"].as_u64().unwrap_or(0);
                if let Some((_, api_id)) = self
                    .pending_no_reply_message_id
                    .take_if(|(legacy_id, _)| *legacy_id == id)
                {
                    vec![ServerFrame::reply(api_id, ApiEvent::Ok)]
                } else {
                    vec![]
                }
            }
            "split_response" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some((_, api_id)) = self
                    .pending_fork_id
                    .take_if(|(legacy_id, _)| *legacy_id == id)
                else {
                    return vec![];
                };
                let session_id = event["new_session_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let metadata = Self::resolve_session_metadata(&session_id);
                let active_products = self.active_products_for(&session_id);
                vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::SessionForked {
                        session: SessionInfo {
                            user_connected: self.user_connected_sessions.contains(&session_id)
                                || !active_products.is_empty(),
                            active_products,
                            edit_stats: None,
                            parent_session_id: None,
                            agent_label: None,
                            swarm_status: None,
                            transcript_bytes: Self::transcript_bytes(&session_id),
                            saved: metadata.as_ref().is_some_and(|value| value.saved),
                            updated_at_ms: Self::session_modified_ms(&session_id)
                                .map(|value| value as i64),
                            last_active_at_ms: metadata
                                .as_ref()
                                .and_then(|value| value.last_active_at_ms),
                            session_id,
                            working_dir: metadata
                                .as_ref()
                                .and_then(|value| value.working_dir.clone()),
                            title: event["new_session_name"]
                                .as_str()
                                .map(str::to_string)
                                .or_else(|| {
                                    metadata
                                        .as_ref()
                                        .and_then(PersistedSessionMetadata::display_title)
                                }),
                            status: "idle".into(),
                            archived: false,
                            archived_at_ms: None,
                            save_label: metadata
                                .as_ref()
                                .and_then(PersistedSessionMetadata::save_label),
                            source: None,
                            external_session_id: None,
                            external_path: None,
                            external_project_name: None,
                            imported: false,
                            sync_stale: false,
                        },
                    },
                )]
            }
            "pong" => self
                .take_simple(event["id"].as_u64().unwrap_or(0), SimpleKind::Ping)
                .map(|api_id| vec![ServerFrame::reply(api_id, ApiEvent::Pong)])
                .unwrap_or_default(),
            "history" => {
                let id = event["id"].as_u64().unwrap_or(0);
                // The daemon volunteers the full session set on `history`,
                // which is the only place it appears: remember it so
                // `list_sessions` can answer with more than this connection.
                self.note_sessions(event);
                if let Some(api_id) = self.take_simple(id, SimpleKind::OkOnHistory) {
                    return vec![ServerFrame::reply(api_id, ApiEvent::Ok)];
                }
                if self
                    .pending_recovery_history
                    .as_ref()
                    .is_some_and(|(subscribe_id, target)| {
                        *subscribe_id == id
                            && event["session_id"].as_str().is_some_and(|sid| {
                                !sid.is_empty()
                                    && target.as_deref().is_none_or(|target| target == sid)
                            })
                    })
                {
                    self.pending_recovery_history = None;
                    let mut frames: Vec<_> = Self::attachment_recovery(event).into_iter().collect();
                    frames.extend(Self::side_panel_frame(
                        event["session_id"].as_str().unwrap_or(""),
                        &event["side_panel"],
                    ));
                    frames.extend(Self::applet_frame(
                        event["session_id"].as_str().unwrap_or(""),
                        &event["applets"],
                    ));
                    frames.extend(Self::file_changes_frame(
                        event["session_id"].as_str().unwrap_or(""),
                        &event["file_changes"],
                    ));
                    return frames;
                }
                // The catalog probe rides the same `history` reply shape but
                // carries no messages: it is model identity, not transcript.
                if self.pending_model_probe == Some(id) {
                    self.pending_model_probe = None;
                    self.note_models(event);
                    return vec![
                        ServerFrame::event(self.model_info(session(self), event)),
                        ServerFrame::event(self.runtime_info()),
                    ];
                }
                // A `list_models` that arrived before the catalog did: the
                // client asked too early, so answer it now that it is here.
                if let Some(api_id) = self.take_simple(id, SimpleKind::Models) {
                    self.note_models(event);
                    return vec![ServerFrame::reply(
                        api_id,
                        ApiEvent::Models {
                            session_id: session(self),
                            models: self.available_models.clone(),
                            current: self.current_model.clone(),
                        },
                    )];
                }
                if let Some(api_id) = self.take_simple(id, SimpleKind::RuntimeInfo) {
                    self.note_models(event);
                    return vec![ServerFrame::reply(api_id, self.runtime_info())];
                }
                let Some(api_id) = self.take_simple(id, SimpleKind::History) else {
                    return vec![];
                };
                let mut messages: Vec<HistoryMessage> = event["messages"]
                    .as_array()
                    .map(|messages| {
                        messages
                            .iter()
                            .map(|m| {
                                let role = m["role"].as_str().unwrap_or("").to_string();
                                let content = m["content"].as_str().unwrap_or("").to_string();
                                let trimmed = content.trim_start();
                                let is_internal = m["is_engine_internal"].as_bool() == Some(true)
                                    || (role == "system"
                                        && !trimmed.starts_with("Earlier conversation compacted"))
                                    || (role == "user"
                                        && (trimmed.starts_with("[System reminder:")
                                            || trimmed.starts_with("<system-reminder>")
                                            || trimmed.starts_with(
                                                "[Older tool screenshot omitted from history to bound transcript size:",
                                            )));
                                let (origin, visibility) = if is_internal {
                                    (
                                        Some(MessageOrigin::EngineInternal),
                                        Some(MessageVisibility::Hidden),
                                    )
                                } else if role == "user" {
                                    (
                                        Some(MessageOrigin::UserTyped),
                                        Some(MessageVisibility::Visible),
                                    )
                                } else {
                                    (None, Some(MessageVisibility::Visible))
                                };
                                HistoryMessage {
                                    response_stats: serde_json::from_value(
                                        m["response_stats"].clone(),
                                    )
                                    .unwrap_or(None),
                                    role,
                                    content,
                                    tool: Self::history_tool(m),
                                    origin,
                                    visibility,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // A stored terminal-looking row can still belong to a running
                // turn (e.g. an automatic continuation). Do not show a footer yet.
                if history_activity == Some(true) {
                    let start = messages.iter().rposition(|m| m.role == "user").unwrap_or(0);
                    for message in &mut messages[start..] {
                        message.response_stats = None;
                    }
                }
                let images = serde_json::from_value(event["images"].clone()).unwrap_or_default();
                let mut frames = vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::History {
                        session_id: session(self),
                        messages,
                        images,
                        has_more: false,
                        next_before_index: None,
                        total_messages: None,
                    },
                )];
                // A snapshot requested before newer stream/terminal events must
                // not resurrect a completed turn or stop a newly started one.
                let fresh_activity =
                    self.pending_activity_snapshots.remove(&id) == Some(self.activity_version);
                if fresh_activity && let Some(active) = history_activity {
                    self.observed_turn_active = active;
                    frames.push(ServerFrame::event(ApiEvent::SessionStatus {
                        session_id: session(self),
                        status: if active { "running" } else { "idle" }.into(),
                        pending_soft_interrupts: None,
                    }));
                }
                // Correlation establishes ownership, but reject a conflicting
                // explicit session id rather than hydrating the wrong panel.
                if event["session_id"]
                    .as_str()
                    .is_none_or(|sid| Some(sid) == self.session_id.as_deref())
                {
                    frames.extend(Self::side_panel_frame(&session(self), &event["side_panel"]));
                    frames.extend(Self::applet_frame(&session(self), &event["applets"]));
                    frames.extend(Self::file_changes_frame(
                        &session(self),
                        &event["file_changes"],
                    ));
                }
                frames
            }
            "history_page" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::History) else {
                    return vec![];
                };
                let mut messages: Vec<HistoryMessage> = event["messages"]
                    .as_array()
                    .map(|messages| {
                        messages
                            .iter()
                            .map(|m| {
                                let role = m["role"].as_str().unwrap_or("").to_string();
                                let content = m["content"].as_str().unwrap_or("").to_string();
                                let trimmed = content.trim_start();
                                let is_internal = m["is_engine_internal"].as_bool() == Some(true)
                                    || (role == "system"
                                        && !trimmed.starts_with("Earlier conversation compacted"))
                                    || (role == "user"
                                        && (trimmed.starts_with("[System reminder:")
                                            || trimmed.starts_with("<system-reminder>")
                                            || trimmed.starts_with(
                                                "[Older tool screenshot omitted from history to bound transcript size:",
                                            )));
                                let (origin, visibility) = if is_internal {
                                    (
                                        Some(MessageOrigin::EngineInternal),
                                        Some(MessageVisibility::Hidden),
                                    )
                                } else if role == "user" {
                                    (
                                        Some(MessageOrigin::UserTyped),
                                        Some(MessageVisibility::Visible),
                                    )
                                } else {
                                    (None, Some(MessageVisibility::Visible))
                                };
                                HistoryMessage {
                                    response_stats: serde_json::from_value(
                                        m["response_stats"].clone(),
                                    )
                                    .unwrap_or(None),
                                    role,
                                    content,
                                    tool: Self::history_tool(m),
                                    origin,
                                    visibility,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if history_activity == Some(true) {
                    let start = messages.iter().rposition(|m| m.role == "user").unwrap_or(0);
                    for message in &mut messages[start..] {
                        message.response_stats = None;
                    }
                }
                let images = serde_json::from_value(event["images"].clone()).unwrap_or_default();
                let has_more = event["has_more"].as_bool().unwrap_or(false);
                let next_before_index = event["next_before_index"]
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok());
                let total_messages = event["total_messages"]
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok());
                let mut frames = vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::History {
                        session_id: session(self),
                        messages,
                        images,
                        has_more,
                        next_before_index,
                        total_messages,
                    },
                )];
                let fresh_activity =
                    self.pending_activity_snapshots.remove(&id) == Some(self.activity_version);
                if fresh_activity && let Some(active) = history_activity {
                    self.observed_turn_active = active;
                    frames.push(ServerFrame::event(ApiEvent::SessionStatus {
                        session_id: session(self),
                        status: if active { "running" } else { "idle" }.into(),
                        pending_soft_interrupts: None,
                    }));
                }
                if event["session_id"]
                    .as_str()
                    .is_none_or(|sid| Some(sid) == self.session_id.as_deref())
                {
                    frames.extend(Self::side_panel_frame(&session(self), &event["side_panel"]));
                    frames.extend(Self::applet_frame(&session(self), &event["applets"]));
                    frames.extend(Self::file_changes_frame(
                        &session(self),
                        &event["file_changes"],
                    ));
                }
                frames
            }
            // The model can change mid-session (`/model`, a cycle, or an auth
            // change re-resolving the route), so both pushes are forwarded.
            "context_cap_changed" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let reply_to = self.take_simple(id, SimpleKind::ContextCap);
                let changed = ApiEvent::ContextCapChanged {
                    session_id: event["session_id"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| session(self)),
                    max_context_tokens: event["max_context_tokens"]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|n| *n != 0),
                    effective_budget: event["effective_budget"]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .unwrap_or(0),
                };
                let mut frames = vec![ServerFrame::event(changed.clone())];
                if let Some(api_id) = reply_to {
                    frames.push(ServerFrame::reply(api_id, changed));
                }
                frames
            }
            "model_changed" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let reply_to = self.take_simple(id, SimpleKind::Model);
                // The daemon reports a rejected switch in-band, as an `error`
                // field on the success event rather than as an error frame.
                // Relayed as a real error so a client sees a failed request
                // instead of a silent no-op that leaves the picker wrong.
                if let Some(error) = event["error"].as_str() {
                    let frame = api_error_from_daemon_message(
                        crate::capabilities::classify_daemon_error(
                            error,
                            ErrorCode::InvalidRequest,
                        ),
                        error.to_string(),
                        None,
                        None,
                    );
                    return match reply_to {
                        Some(api_id) => vec![ServerFrame::reply(api_id, frame)],
                        None => vec![],
                    };
                }
                if let Some(model) = event["model"].as_str() {
                    self.current_model = Some(model.to_string());
                }
                if let Some(provider) = event["provider_name"].as_str() {
                    self.note_provider(provider);
                }
                self.note_credential(event);
                // Newer daemons report the effort the switched-to model runs
                // with (`null` when the switch cleared it). Older ones omit
                // the key, so the cached value is kept as before.
                if event.get("reasoning_effort").is_some() {
                    self.current_effort = event["reasoning_effort"].as_str().map(str::to_string);
                }
                let info = ApiEvent::ModelInfo {
                    session_id: session(self),
                    provider: self.current_provider.clone(),
                    model: self.current_model.clone(),
                    reasoning_effort: self.current_effort.clone(),
                    auth_method: self.current_credential.clone(),
                    account_label: self.current_account.clone(),
                };
                // Both a reply and a broadcast: the caller needs its request
                // resolved, and every other client watching the session needs
                // to know the model moved under them.
                match reply_to {
                    Some(api_id) => vec![
                        ServerFrame::reply(api_id, ApiEvent::Ok),
                        ServerFrame::event(info),
                    ],
                    None => vec![ServerFrame::event(info)],
                }
            }
            "reasoning_effort_changed" => {
                let id = event["id"].as_u64().unwrap_or(0);
                // Remember the new effort even when the change was requested by
                // another client, so later identity events stay truthful.
                // A success without `effort` means the provider now runs with
                // none (e.g. `none` normalised away), which is also a change.
                let changed = event["error"].as_str().is_none() && {
                    let effort = event["effort"].as_str().map(str::to_string);
                    let moved = self.current_effort != effort;
                    self.current_effort = effort;
                    moved
                };
                // A successful change is also broadcast as identity, mirroring
                // model_changed: every attached client needs to know the
                // effort moved under it, not only the one that asked.
                let info = changed.then(|| {
                    ServerFrame::event(ApiEvent::ModelInfo {
                        session_id: session(self),
                        provider: self.current_provider.clone(),
                        model: self.current_model.clone(),
                        reasoning_effort: self.current_effort.clone(),
                        auth_method: self.current_credential.clone(),
                        account_label: self.current_account.clone(),
                    })
                });
                let Some(api_id) = self.take_simple(id, SimpleKind::ReasoningEffort) else {
                    return info.into_iter().collect();
                };
                match event["error"].as_str() {
                    Some(error) => vec![ServerFrame::reply(
                        api_id,
                        ApiEvent::Error {
                            code: crate::capabilities::classify_daemon_error(
                                error,
                                ErrorCode::InvalidRequest,
                            ),
                            message: error.to_string(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        },
                    )],
                    None => std::iter::once(ServerFrame::reply(api_id, ApiEvent::Ok))
                        .chain(info)
                        .collect(),
                }
            }
            // Compaction is scheduled, not performed inline, and the daemon
            // reports refusal via `success: false` with a reason rather than
            // an error frame. Relayed as a real error so a client is not told
            // "done" about work that never happened.
            "compact_result" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::Compact) else {
                    return vec![];
                };
                let message = event["message"].as_str().unwrap_or("").to_string();
                if event["success"].as_bool() == Some(false) {
                    return vec![ServerFrame::reply(
                        api_id,
                        ApiEvent::Error {
                            code: crate::capabilities::classify_daemon_error(
                                &message,
                                ErrorCode::InvalidRequest,
                            ),
                            message,
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        },
                    )];
                }
                vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::Compacted {
                        session_id: session(self),
                        message,
                    },
                )]
            }
            "session_renamed" => {
                let session_id = event["session_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| session(self));
                vec![ServerFrame::event(ApiEvent::SessionRenamed {
                    session_id,
                    title: event["title"].as_str().map(str::to_string),
                    display_title: event["display_title"].as_str().unwrap_or("").to_string(),
                })]
            }
            "model_usage_updated" => {
                let route = &event["route"];
                let (Some(model), Some(provider), Some(api_method), Ok(usage)) = (
                    route["model"].as_str(),
                    route["provider"].as_str(),
                    route["api_method"].as_str(),
                    serde_json::from_value::<rayucode_harness_api::ModelUsage>(
                        route["usage"].clone(),
                    ),
                ) else {
                    return vec![];
                };
                let observed = self
                    .model_usage_updates
                    .entry((model.into(), provider.into(), api_method.into()))
                    .or_default();
                observed.merge_observation(&usage);
                for cached in &mut self.available_routes {
                    if model == cached.model
                        && provider == cached.provider
                        && api_method == cached.api_method
                    {
                        cached
                            .usage
                            .get_or_insert_with(Default::default)
                            .merge_observation(observed);
                    }
                }
                vec![ServerFrame::event(self.runtime_info())]
            }
            "available_models_updated" => {
                self.note_models(event);
                vec![
                    ServerFrame::event(self.model_info(session(self), event)),
                    ServerFrame::event(self.runtime_info()),
                ]
            }
            // Background-task traffic reaches clients as a notification whose
            // body is the markdown the TUI renders. The API refuses to make
            // clients re-derive a progress bar from prose, so the two shapes
            // that matter (a progress tick and a task finishing) are parsed
            // into one typed event. Swarm-scoped inter-agent messages and
            // worker completion reports are forwarded as `swarm_message`.
            "notification" => {
                let message = event["message"].as_str().unwrap_or("");
                if let Some(mut progress) = parse_background_notification(message) {
                    progress.session_id = session(self);
                    return vec![ServerFrame::event(progress.into_event())];
                }
                let notif_type = &event["notification_type"];
                let notif_kind = notif_type["kind"].as_str().unwrap_or("");
                let scope = notif_type["scope"].as_str().unwrap_or("");
                if notif_kind == "message"
                    && matches!(
                        scope,
                        "dm" | "cross_swarm_dm" | "broadcast" | "channel" | "swarm"
                    )
                {
                    let from_session = event["from_session"].as_str().unwrap_or("").to_string();
                    let from_name = event["from_name"].as_str().map(str::to_string);
                    let channel = notif_type["channel"].as_str().map(str::to_string);
                    let tldr = notif_type["tldr"].as_str().map(str::to_string);
                    let attached_session = session(self);
                    let is_direct = matches!(scope, "dm" | "cross_swarm_dm" | "swarm");
                    let derived_kind = if scope == "swarm"
                        && (message.to_ascii_lowercase().contains("completed")
                            || message.to_ascii_lowercase().contains("finished")
                            || message.to_ascii_lowercase().contains("output"))
                    {
                        "completion".to_string()
                    } else if scope == "dm" && message.starts_with("Cross-swarm DM") {
                        "cross_swarm_dm".to_string()
                    } else {
                        scope.to_string()
                    };
                    let timestamp_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    return vec![ServerFrame::event(ApiEvent::SwarmMessage {
                        session_id: attached_session.clone(),
                        swarm_id: event["swarm_id"].as_str().map(str::to_string),
                        seq: event["seq"].as_u64(),
                        kind: derived_kind,
                        from_session,
                        from_name,
                        to_session: if is_direct && !attached_session.is_empty() {
                            Some(attached_session)
                        } else {
                            None
                        },
                        to_name: None,
                        channel,
                        tldr,
                        message: message.to_string(),
                        timestamp_ms,
                    })];
                }
                vec![]
            }
            "swarm_status" => {
                let members = event["members"].as_array().cloned().unwrap_or_default();
                let subagents = event["subagents"].as_array().cloned().unwrap_or_default();
                let swarm_id = event["swarm_id"].as_str().map(str::to_string).or_else(|| {
                    members.iter().find_map(|member| {
                        member["runtime"]["swarm_id"]
                            .as_str()
                            .or_else(|| member["swarm_id"].as_str())
                            .map(str::to_string)
                    })
                });
                vec![ServerFrame::event(ApiEvent::SwarmStatus {
                    session_id: session(self),
                    swarm_id,
                    members,
                    subagents,
                })]
            }
            "ack" => {
                let id = event["id"].as_u64().unwrap_or(0);
                // The daemon acking the in-flight `message` is the proof the
                // agent has the text: report it as its own event so a client
                // can move a message from "sent" to "acknowledged" without
                // waiting for the first token of the reply.
                if self.pending_message_id == Some(id) {
                    // Acceptance starts a turn before any provider output. An
                    // older idle snapshot must not stop this pre-stream turn.
                    self.observed_turn_active = true;
                    self.activity_version += 1;
                    return vec![ServerFrame::event(ApiEvent::MessageAccepted {
                        session_id: session(self),
                    })];
                }
                let Some(index) = self
                    .pending_simple
                    .iter()
                    .position(|(legacy_id, _, _)| *legacy_id == id)
                else {
                    return vec![];
                };
                let (_, api_id, kind) = self.pending_simple.remove(index);
                match kind {
                    SimpleKind::Ok | SimpleKind::ToolControl => {
                        vec![ServerFrame::reply(api_id, ApiEvent::Ok)]
                    }
                    SimpleKind::SetPermissionMode { session_id, mode } => {
                        let mut frames = vec![ServerFrame::reply(api_id, ApiEvent::Ok)];
                        // The caller's own change is always confirmed; only
                        // the daemon's follow-up broadcast is deduplicated.
                        self.last_permission_mode = None;
                        frames.extend(self.permission_mode_frame(session_id, mode));
                        frames
                    }
                    SimpleKind::Credential {
                        provider,
                        configured,
                    } => vec![ServerFrame::reply(
                        api_id,
                        ApiEvent::CredentialUpdated {
                            provider,
                            configured,
                        },
                    )],
                    // Acks are not terminal replies for richer request kinds.
                    other => {
                        self.pending_simple.push((id, api_id, other));
                        vec![]
                    }
                }
            }
            "error" => {
                let id = event["id"].as_u64().unwrap_or(0);
                if let Some(reply) = self.control_error_reply(id, event) {
                    return vec![reply];
                }
                self.activity_version += 1;
                self.observed_turn_active = false;
                let id = event["id"].as_u64().unwrap_or(0);
                self.pending_control_done_ids.remove(&id);
                self.pending_activity_snapshots.remove(&id);
                if let Some((state_id, api_id, target)) = self.pending_attach_id.as_ref()
                    && (self.pending_attach_subscribe_id == Some(id) || *state_id == id)
                {
                    let api_id = *api_id;
                    let code = if target.is_some() {
                        ErrorCode::UnknownSession
                    } else {
                        ErrorCode::Internal
                    };
                    self.pending_attach_id = None;
                    self.pending_attach_subscribe_id = None;
                    self.pending_model_probe = None;
                    self.pending_recovery_history = None;
                    return vec![ServerFrame::reply(
                        api_id,
                        ApiEvent::Error {
                            code,
                            message: event["message"].as_str().unwrap_or("").to_string(),
                            detail_code: None,
                            model_code: None,
                            request_url: None,
                            retry_after_secs: None,
                            notice: None,
                        },
                    )];
                }
                self.pending_soft_interrupt_ids
                    .retain(|pending_id| *pending_id != id);
                let message = event["message"].as_str().unwrap_or("").to_string();
                // A turn that fails ends with `error` *instead of* `done`, so
                // the turn is over: forget the pending message, or a later
                // unrelated `done` carrying the same id would be reported as
                // this turn finishing.
                if self.pending_message_id == Some(id) {
                    self.pending_message_id = None;
                }
                let no_reply_api_id = self
                    .pending_no_reply_message_id
                    .filter(|(legacy_id, _)| *legacy_id == id)
                    .map(|(_, api_id)| api_id);
                if no_reply_api_id.is_some() {
                    self.pending_no_reply_message_id = None;
                }
                let fork_api_id = self
                    .pending_fork_id
                    .filter(|(legacy_id, _)| *legacy_id == id)
                    .map(|(_, api_id)| api_id);
                if fork_api_id.is_some() {
                    self.pending_fork_id = None;
                }
                // Route to a pending request when possible, else stream it.
                let reply_to = no_reply_api_id.or(fork_api_id).or_else(|| {
                    self.pending_simple
                        .iter()
                        .position(|(legacy_id, _, _)| *legacy_id == id)
                        .map(|index| self.pending_simple.remove(index).1)
                });
                let retry_after_secs = event["retry_after_secs"].as_u64();
                let notice = if reply_to.is_none() {
                    self.pending_turn_notice.take()
                } else {
                    None
                };
                let frame_event = api_error_from_daemon_message(
                    crate::capabilities::classify_daemon_error(&message, ErrorCode::Internal),
                    message,
                    retry_after_secs,
                    notice,
                );
                let mut frames = vec![match reply_to {
                    Some(api_id) => ServerFrame::reply(api_id, frame_event),
                    None => ServerFrame::event(frame_event),
                }];
                if reply_to.is_none() && self.turn_stop_reported {
                    self.turn_stop_reported = false;
                    self.pending_message_id = None;
                    self.pending_soft_interrupt_ids.clear();
                    frames.extend(self.finish_text());
                    self.text_attempt.clear();
                    frames.push(ServerFrame::event(ApiEvent::TurnDone {
                        session_id: session(self),
                        pending_soft_interrupts: self.pending_soft_interrupts_at_done.take(),
                    }));
                }
                frames
            }
            "soft_interrupt_injected" => {
                // Daemon-originated injections (background task results,
                // system notes) are also turn boundaries an embedder may care
                // about, so forward every injection, not only id-bearing ones.
                let client_ids = event["client_ids"]
                    .as_array()
                    .map(|ids| {
                        ids.iter()
                            .filter_map(|id| id.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                // Injection precedes the response that sees it: whatever text
                // was open belongs to the previous response.
                let mut frames = self.finish_text();
                self.observed_turn_active = true;
                self.activity_version += 1;
                frames.push(ServerFrame::event(ApiEvent::SoftInterruptInjected {
                    session_id: session(self),
                    client_ids,
                    point: event["point"].as_str().unwrap_or("").to_string(),
                    tools_skipped: event["tools_skipped"].as_u64().map(|n| n as u32),
                    display_role: event["display_role"].as_str().map(str::to_string),
                }));
                frames
            }
            "soft_interrupt_queue" => {
                let pending = event["pending"].as_u64().unwrap_or(0) as u32;
                self.pending_soft_interrupts_at_done = (pending > 0).then_some(pending);
                vec![]
            }
            "soft_interrupts_cancelled" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::SoftInterruptCancel) else {
                    return vec![];
                };
                let strings = |key: &str| -> Vec<String> {
                    event[key]
                        .as_array()
                        .map(|ids| {
                            ids.iter()
                                .filter_map(|id| id.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::SoftInterruptsCancelled {
                        cancelled: strings("cancelled"),
                        not_queued: strings("not_queued"),
                    },
                )]
            }
            "background_tool_result" => {
                let id = event["id"].as_u64().unwrap_or(0);
                let Some(api_id) = self.take_simple(id, SimpleKind::BackgroundTool) else {
                    return vec![];
                };
                vec![ServerFrame::reply(
                    api_id,
                    ApiEvent::BackgroundToolResult {
                        moved: event["moved"].as_bool().unwrap_or(false),
                        tool_call_id: event["tool_call_id"].as_str().map(str::to_string),
                        tool_name: event["tool_name"].as_str().map(str::to_string),
                    },
                )]
            }
            // Everything else on the legacy stream is not part of the stable
            // API surface yet; drop it.
            _ => vec![],
        };
        for frame in &mut frames {
            if let ApiEvent::Attached { session } | ApiEvent::SessionForked { session } =
                &mut frame.event
            {
                rayucode_harness_api::enrich_sessions_from_local_edit_stats(std::slice::from_mut(
                    session,
                ));
                rayucode_harness_api::enrich_sessions_from_local_swarm_state(std::slice::from_mut(
                    session,
                ));
            }
        }
        frames
    }

    /// Read provider/model identity out of any legacy event that carries the
    /// `provider_name`/`provider_model` pair (the catalog reply and the
    /// available-models push both do).
    /// Remember the catalog carried by any legacy event that has one.
    ///
    /// The daemon reports models on attach and on every change; caching here
    /// is what lets `list_models` answer without a round trip.
    fn note_models(&mut self, event: &Value) {
        self.model_catalog_loaded = true;
        if let Some(models) = event["available_models"].as_array() {
            let names: Vec<String> = models
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect();
            self.available_models = names;
        }
        if let Some(model) = event["provider_model"].as_str() {
            self.current_model = Some(model.to_string());
        }
        if let Some(provider) = event["provider_name"].as_str() {
            self.note_provider(provider);
        }
        self.note_credential(event);
        if event.get("reasoning_effort").is_some() {
            self.current_effort = event["reasoning_effort"].as_str().map(str::to_string);
        }
        if let Some(routes) = event["available_model_routes"].as_array() {
            self.available_routes = routes
                .iter()
                .filter_map(|route| {
                    let mut info = ModelRouteInfo {
                        model: route["model"].as_str()?.to_string(),
                        provider: route["provider"].as_str()?.to_string(),
                        api_method: route["api_method"].as_str()?.to_string(),
                        available: route["available"].as_bool().unwrap_or(false),
                        presentation: serde_json::from_value(route["presentation"].clone())
                            .unwrap_or(None),
                        detail: route["detail"].as_str().unwrap_or("").to_string(),
                        usage: serde_json::from_value(route["usage"].clone()).unwrap_or(None),
                        supported_efforts: Vec::new(),
                        default_effort: None,
                        context_window: route["context_window"].as_u64(),
                        access: serde_json::from_value(route["access"].clone()).unwrap_or(None),
                    };
                    crate::capabilities::enrich_model_route(&mut info);
                    Some(info)
                })
                .collect();
            for route in &mut self.available_routes {
                if let Some(usage) = self.model_usage_updates.get(&(
                    route.model.clone(),
                    route.provider.clone(),
                    route.api_method.clone(),
                )) {
                    route
                        .usage
                        .get_or_insert_with(Default::default)
                        .merge_observation(usage);
                }
            }
        }
    }

    fn canonical_provider_identity(provider: &str) -> String {
        let normalized = provider.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "claude" | "anthropic" => "anthropic".to_string(),
            "openai" | "codex" => "openai".to_string(),
            _ => normalized,
        }
    }

    fn note_provider(&mut self, provider: &str) {
        let trimmed = provider.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(previous) = self.current_provider.as_deref()
            && Self::canonical_provider_identity(previous)
                != Self::canonical_provider_identity(trimmed)
        {
            // Effort is provider-specific. ModelChanged and auth pushes can
            // omit it, so never carry the previous provider's setting across.
            self.current_effort = None;
        }
        self.current_provider = Some(trimmed.to_string());
    }

    /// Remember the credential the daemon resolved, when the event says.
    /// Older daemons omit the key, which keeps the last known value.
    fn note_credential(&mut self, event: &Value) {
        if let Some(credential) = event.get("resolved_credential") {
            self.current_credential = credential.as_str().map(str::to_string);
        }
        if let Some(label) = event.get("provider_oauth_account_label") {
            self.current_account = label
                .as_str()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string);
        }
    }

    fn runtime_info(&self) -> ApiEvent {
        ApiEvent::RuntimeInfo {
            session_id: self.session_id.clone().unwrap_or_default(),
            provider: self.current_provider.clone(),
            model: self.current_model.clone(),
            reasoning_effort: self.current_effort.clone(),
            auth_method: self.current_credential.clone(),
            account_label: self.current_account.clone(),
            routes: self.available_routes.clone(),
        }
    }

    fn model_info(&self, session_id: String, event: &Value) -> ApiEvent {
        ApiEvent::ModelInfo {
            session_id,
            provider: event["provider_name"].as_str().map(str::to_string),
            model: event["provider_model"].as_str().map(str::to_string),
            reasoning_effort: event["reasoning_effort"]
                .as_str()
                .map(str::to_string)
                .or_else(|| self.current_effort.clone()),
            auth_method: self.current_credential.clone(),
            account_label: self.current_account.clone(),
        }
    }

    /// True when `path`, or any ancestor, looks like a rayucode source checkout.
    ///
    /// Matched by content (a workspace manifest next to the crates directory)
    /// rather than by name, so a clone in any directory is recognised.
    fn path_is_inside_rayucode_repo(path: &str) -> bool {
        let mut current = Some(std::path::Path::new(path));
        while let Some(dir) = current {
            if dir.join("Cargo.toml").is_file() && dir.join("crates/rayucode-base").is_dir() {
                return true;
            }
            current = dir.parent();
        }
        false
    }

    /// Path of a session's persisted record, or `None` if the id is not a
    /// plain session id.
    ///
    /// One funnel for three reasons. It honours `RAYU_HOME`, without which a
    /// launched instance reads the *user's* sessions: `peek_session` served
    /// the real transcripts of the rayu instance the user runs interactively, which
    /// defeats the isolation an embedded instance exists to provide. It
    /// rejects ids that are not bare session ids, since the id comes straight
    /// off the wire and is interpolated into a path, so `../../.ssh/id_rsa`
    /// would otherwise be read and returned. And it keeps the three callers
    /// from drifting apart, which is how the first two problems survived
    /// being fixed anywhere else.
    fn session_record_path(session_id: &str) -> Option<std::path::PathBuf> {
        // Session ids are `session_<name>_<millis>_<hex>`; anything with a
        // separator or a parent reference is not one.
        if session_id.is_empty()
            || session_id.len() > 128
            || !session_id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            return None;
        }
        let home = match std::env::var_os("RAYU_HOME") {
            Some(home) => std::path::PathBuf::from(home),
            None => std::path::Path::new(&std::env::var_os("HOME")?).join(".rayu"),
        };
        Some(home.join("sessions").join(format!("{session_id}.json")))
    }

    /// Metadata of a session, read from its persisted record.
    ///
    /// The legacy `history` event lists session *ids* only, but the strip
    /// groups by directory, so the bridge resolves them from the same files
    /// the daemon persists. Best-effort by design: an unreadable or missing
    /// record simply leaves the session ungrouped rather than failing the
    /// list. Session records can be hundreds of megabytes, while the fields we
    /// need are written in the small header and trailer. Reading bounded windows
    /// avoids parsing every transcript message just to populate the sidebar.
    fn resolve_session_metadata(session_id: &str) -> Option<PersistedSessionMetadata> {
        let path = Self::session_record_path(session_id)?;
        // A missing or malformed record is expected (a session may predate the
        // fields, or be mid-write), and the only cost is missing metadata, so
        // this degrades rather than failing the whole session list or attach.
        const WINDOW: usize = 64 * 1024;
        let mut file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let head_len = usize::try_from(len.min(WINDOW as u64)).ok()?;
        let mut head = vec![0; head_len];
        file.read_exact(&mut head).ok()?;
        let tail = if len > WINDOW as u64 {
            file.seek(SeekFrom::End(-(WINDOW as i64))).ok()?;
            let mut tail = vec![0; WINDOW];
            file.read_exact(&mut tail).ok()?;
            tail
        } else {
            Vec::new()
        };
        Some(PersistedSessionMetadata {
            title: Self::metadata_string(&head, "title", false),
            custom_title: Self::metadata_string(&tail, "custom_title", true)
                .or_else(|| Self::metadata_string(&head, "custom_title", true)),
            todo_title: None,
            saved: Self::metadata_bool(&tail, "saved", true)
                .or_else(|| Self::metadata_bool(&head, "saved", false))
                .unwrap_or(false),
            save_label: Self::metadata_string(&tail, "save_label", true)
                .or_else(|| Self::metadata_string(&head, "save_label", true)),
            updated_at_ms: None,
            last_active_at_ms: None,
            working_dir: Self::metadata_string(&tail, "working_dir", true)
                .or_else(|| Self::metadata_string(&head, "working_dir", true)),
        })
    }

    fn metadata_string(bytes: &[u8], field: &str, last: bool) -> Option<String> {
        let needle = format!("\"{field}\":");
        let mut starts = bytes
            .windows(needle.len())
            .enumerate()
            .filter_map(|(at, window)| (window == needle.as_bytes()).then_some(at + needle.len()));
        let start = if last {
            starts.next_back()?
        } else {
            starts.next()?
        };
        Option::<String>::deserialize(&mut serde_json::Deserializer::from_slice(&bytes[start..]))
            .ok()
            .flatten()
    }

    fn metadata_bool(bytes: &[u8], field: &str, last: bool) -> Option<bool> {
        let needle = format!("\"{field}\":");
        let mut starts = bytes
            .windows(needle.len())
            .enumerate()
            .filter_map(|(at, window)| (window == needle.as_bytes()).then_some(at + needle.len()));
        let start = if last {
            starts.next_back()?
        } else {
            starts.next()?
        };
        bool::deserialize(&mut serde_json::Deserializer::from_slice(&bytes[start..])).ok()
    }

    fn resolve_working_dir(session_id: &str) -> Option<String> {
        Self::resolve_session_metadata(session_id)?.working_dir
    }

    /// Size of a session's stored record, in bytes.
    ///
    /// A stat rather than a parse: this runs for every session on every list
    /// request, and deserializing a dozen multi-megabyte transcripts to count
    /// their characters would make the cheap call expensive. The file is
    /// almost entirely message content, so its size tracks the conversation
    /// closely enough for a client to size or sort by.
    fn transcript_bytes(session_id: &str) -> Option<u64> {
        let path = Self::session_record_path(session_id)?;
        std::fs::metadata(path).ok().map(|meta| meta.len())
    }

    fn session_modified_ms(session_id: &str) -> Option<u64> {
        Self::session_record_path(session_id)?
            .metadata()
            .ok()?
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_millis() as u64)
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    /// Rayu home for a todo-state request, rejecting ids unsafe for a path.
    fn todo_home(session_id: &str) -> Result<std::path::PathBuf, (ErrorCode, String)> {
        if !rayucode_todo_policy::store::is_safe_session_id(session_id) {
            return Err((ErrorCode::InvalidRequest, "invalid session_id".to_string()));
        }
        Self::rayu_home().ok_or_else(|| (ErrorCode::Internal, "no rayu home".to_string()))
    }

    fn rayu_home() -> Option<std::path::PathBuf> {
        // Same resolution as the engine (`RAYU_HOME`, then `RAYU_CONFIG_DIR`,
        // then `~/.rayu`), or the bridge reads todos and indexes from a
        // different directory than the daemon writes them to.
        rayucode_base::storage::rayu_dir().ok()
    }

    fn recent_session_index_path() -> Option<std::path::PathBuf> {
        Some(Self::rayu_home()?.join("session-metadata-v1.sqlite3"))
    }

    /// Name sessions recorded before first-prompt titles existed. Each
    /// session is derived once and cached in the shared index (an empty
    /// value marks "no usable prompt"). The work is time-boxed per request,
    /// newest first, so a large backlog is spread across list calls.
    fn backfill_prompt_titles(
        ids: &BTreeSet<String>,
        indexed: &BTreeMap<String, RecentSessionIndexEntry>,
        metadata: &mut BTreeMap<String, PersistedSessionMetadata>,
    ) {
        const BUDGET: std::time::Duration = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        let mut pending: Vec<_> = ids
            .iter()
            .filter_map(|id| indexed.get(id))
            .filter(|entry| entry.generated_title.is_none())
            .collect();
        pending.sort_by_key(|entry| {
            std::cmp::Reverse(entry.last_active_at_ms.unwrap_or(entry.updated_at_ms))
        });
        for entry in pending {
            if started.elapsed() > BUDGET {
                break;
            }
            let id = &entry.session_id;
            let title = Self::first_prompt_title(id);
            // Empty marks "no usable prompt" so the record is not rescanned.
            if let Some(path) = Self::recent_session_index_path()
                && let Ok(connection) = Connection::open(path)
            {
                let _ = connection.execute(
                    "UPDATE recent_sessions SET generated_title = ?2
                     WHERE session_id = ?1 AND generated_title IS NULL",
                    params![id, title.clone().unwrap_or_default()],
                );
            }
            if let Some(title) = title
                && let Some(value) = metadata.get_mut(id)
            {
                value.title = Some(title);
            }
        }
    }

    /// Title derived from a session's first visible user prompt, matching the
    /// runtime's own fallback. Streams the record so only that prompt's text
    /// is materialized, then falls back to the append journal.
    fn first_prompt_title(session_id: &str) -> Option<String> {
        use serde::de::{IgnoredAny, SeqAccess, Visitor};

        #[derive(Deserialize)]
        struct LiteBlock {
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            text: Option<String>,
        }
        #[derive(Deserialize)]
        struct LiteMessage {
            role: String,
            #[serde(default)]
            display_role: Option<IgnoredAny>,
            #[serde(default)]
            content: Vec<LiteBlock>,
        }
        impl LiteMessage {
            fn title(&self) -> Option<String> {
                if self.role != "user" || self.display_role.is_some() {
                    return None;
                }
                let mut texts = self
                    .content
                    .iter()
                    .filter(|block| block.kind == "text")
                    .filter_map(|block| block.text.as_deref());
                let first = texts.next()?;
                if first.trim_start().starts_with("<system-reminder>") {
                    return None;
                }
                std::iter::once(first)
                    .chain(texts)
                    .find_map(rayucode_session_types::prompt_title)
            }
        }
        #[derive(Default)]
        struct FirstPrompt(Option<String>);
        impl<'de> Deserialize<'de> for FirstPrompt {
            fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
                struct Scan;
                impl<'de> Visitor<'de> for Scan {
                    type Value = FirstPrompt;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("a message list")
                    }
                    fn visit_seq<A: SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<FirstPrompt, A::Error> {
                        let mut found = None;
                        while found.is_none() {
                            match seq.next_element::<LiteMessage>()? {
                                Some(message) => found = message.title(),
                                None => return Ok(FirstPrompt(None)),
                            }
                        }
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        Ok(FirstPrompt(found))
                    }
                }
                de.deserialize_seq(Scan)
            }
        }
        #[derive(Deserialize)]
        struct Record {
            #[serde(default)]
            messages: FirstPrompt,
        }
        #[derive(Deserialize)]
        struct JournalEntry {
            #[serde(default)]
            append_messages: FirstPrompt,
        }

        let path = Self::session_record_path(session_id)?;
        let file = std::fs::File::open(&path).ok()?;
        let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::new(file));
        if let Some(title) = Record::deserialize(&mut de).ok().and_then(|r| r.messages.0) {
            return Some(title);
        }
        let journal = path.with_file_name(format!("{session_id}.journal.jsonl"));
        let reader = std::io::BufReader::new(std::fs::File::open(journal).ok()?);
        std::io::BufRead::lines(reader)
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<JournalEntry>(&line).ok())
            .find_map(|entry| entry.append_messages.0)
    }

    fn recent_session_index_entries() -> Vec<RecentSessionIndexEntry> {
        let Some(path) = Self::recent_session_index_path() else {
            return Vec::new();
        };
        let Ok(connection) = Connection::open(path) else {
            return Vec::new();
        };
        if connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 CREATE TABLE IF NOT EXISTS recent_sessions (
                     session_id TEXT PRIMARY KEY NOT NULL,
                     working_dir TEXT,
                     generated_title TEXT,
                     custom_title TEXT,
                     todo_title TEXT,
                     updated_at_ms INTEGER NOT NULL,
                     last_active_at_ms INTEGER,
                     saved INTEGER NOT NULL DEFAULT 0,
                     save_label TEXT
                 );
                 CREATE INDEX IF NOT EXISTS recent_sessions_activity
                 ON recent_sessions(COALESCE(last_active_at_ms, updated_at_ms) DESC);",
            )
            .is_err()
        {
            return Vec::new();
        }
        let _ = connection.execute(
            "ALTER TABLE recent_sessions ADD COLUMN saved INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = connection.execute("ALTER TABLE recent_sessions ADD COLUMN save_label TEXT", []);
        let Ok(mut statement) = connection.prepare(
            "SELECT session_id, working_dir, generated_title, custom_title,
                    todo_title, saved, updated_at_ms, last_active_at_ms, save_label
             FROM recent_sessions
             ORDER BY COALESCE(last_active_at_ms, updated_at_ms) DESC
             LIMIT 500",
        ) else {
            return Vec::new();
        };
        statement
            .query_map([], |row| {
                Ok(RecentSessionIndexEntry {
                    session_id: row.get(0)?,
                    working_dir: row.get(1)?,
                    generated_title: row.get(2)?,
                    custom_title: row.get(3)?,
                    todo_title: row.get(4)?,
                    saved: row.get(5)?,
                    updated_at_ms: row.get(6)?,
                    last_active_at_ms: row.get(7)?,
                    save_label: row.get(8)?,
                })
            })
            .and_then(|rows| rows.collect())
            .unwrap_or_default()
    }

    fn saved_session_ids() -> Vec<String> {
        let Some(path) = Self::recent_session_index_path() else {
            return Vec::new();
        };
        let Ok(connection) = Connection::open(path) else {
            return Vec::new();
        };
        let Ok(mut statement) =
            connection.prepare("SELECT session_id FROM recent_sessions WHERE saved != 0")
        else {
            return Vec::new();
        };
        statement
            .query_map([], |row| row.get(0))
            .and_then(|rows| rows.collect())
            .unwrap_or_default()
    }

    fn write_bootstrap_recent_session_index(ids: &[(SystemTime, String)]) {
        let Some(path) = Self::recent_session_index_path() else {
            return;
        };
        let Ok(mut connection) = Connection::open(path) else {
            return;
        };
        let Ok(transaction) = connection.transaction() else {
            return;
        };
        for (modified, session_id) in ids.iter().take(500) {
            let metadata = Self::resolve_session_metadata(session_id).unwrap_or_default();
            let updated_at_ms = modified
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
                .unwrap_or_default();
            let _ = transaction.execute(
                "INSERT INTO recent_sessions (
                     session_id, working_dir, generated_title, custom_title,
                     todo_title, updated_at_ms, last_active_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)
                 ON CONFLICT(session_id) DO NOTHING",
                params![
                    session_id,
                    metadata.working_dir,
                    metadata.title,
                    metadata.custom_title,
                    updated_at_ms,
                ],
            );
        }
        let _ = transaction.commit();
    }

    fn stored_session_ids(limit: Option<usize>) -> Vec<String> {
        let indexed = Self::recent_session_index_entries();
        if !indexed.is_empty() && limit.is_some_and(|limit| indexed.len() >= limit) {
            return indexed
                .into_iter()
                .take(limit.unwrap_or(usize::MAX))
                .map(|entry| entry.session_id)
                .collect();
        }
        let Some(home) = Self::rayu_home() else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(home.join("sessions")) else {
            return Vec::new();
        };
        let candidates: Vec<(String, std::path::PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let kind = entry.file_type().ok()?;
                let path = entry.path();
                if !kind.is_file() || path.extension()?.to_str()? != "json" {
                    return None;
                }
                let id = path.file_stem()?.to_str()?.to_string();
                Self::session_record_path(&id)
                    .is_some()
                    .then_some((id, path))
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        // `stat` is the dominant cost with 100k+ sessions. Match the TUI picker
        // by doing those independent filesystem calls concurrently rather than
        // serially blocking the API reply long enough for clients to time out.
        // Stat is I/O-bound, so a few threads capture the parallelism; one per
        // core only multiplied allocator arenas in this long-lived process.
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .min(4)
            .min(candidates.len().max(1));
        let chunk_size = candidates.len().div_ceil(workers);
        let mut ids = std::thread::scope(|scope| {
            let handles = candidates.chunks(chunk_size).map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(id, path)| {
                            let modified = path
                                .metadata()
                                .and_then(|metadata| metadata.modified())
                                .unwrap_or(UNIX_EPOCH);
                            (modified, id.clone())
                        })
                        .collect::<Vec<_>>()
                })
            });
            handles
                .flat_map(|handle| handle.join().unwrap_or_default())
                .collect::<Vec<_>>()
        });
        ids.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        Self::write_bootstrap_recent_session_index(&ids);
        if let Some(limit) = limit {
            ids.truncate(limit);
        }
        ids.into_iter().map(|(_, id)| id).collect()
    }

    fn archive_state_path() -> Option<std::path::PathBuf> {
        Some(Self::rayu_home()?.join("sdk-archive.json"))
    }

    fn state_write_guard() -> MutexGuard<'static, ()> {
        static STATE_WRITES: OnceLock<Mutex<()>> = OnceLock::new();
        STATE_WRITES
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn load_archive_state() -> ArchiveState {
        let Some(path) = Self::archive_state_path() else {
            return ArchiveState::default();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return ArchiveState::default();
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return ArchiveState::default();
        };
        let sessions = value["sessions"]
            .as_object()
            .map(|sessions| {
                sessions
                    .iter()
                    .filter_map(|(id, at)| at.as_u64().map(|at| (id.clone(), at)))
                    .collect()
            })
            .unwrap_or_default();
        ArchiveState {
            sessions,
            archive_after_days: value["archive_after_days"].as_u64().map(|days| days as u32),
        }
    }

    fn save_archive_state(state: &ArchiveState) -> Result<(), String> {
        let path =
            Self::archive_state_path().ok_or_else(|| "could not resolve rayu home".to_string())?;
        let parent = path
            .parent()
            .ok_or_else(|| "invalid archive path".to_string())?;
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let value = json!({
            "sessions": state.sessions,
            "archive_after_days": state.archive_after_days,
        });
        Self::atomic_owner_write(
            &path,
            serde_json::to_string_pretty(&value)
                .map_err(|error| error.to_string())?
                .as_bytes(),
        )
    }

    /// Emit `permission_mode_changed` unless the same mode was just reported
    /// for the same session.
    fn permission_mode_frame(
        &mut self,
        session_id: String,
        mode: rayucode_harness_api::PermissionMode,
    ) -> Vec<ServerFrame> {
        if self
            .last_permission_mode
            .as_ref()
            .is_some_and(|(last_session, last_mode)| {
                *last_session == session_id && *last_mode == mode
            })
        {
            return vec![];
        }
        self.last_permission_mode = Some((session_id.clone(), mode));
        vec![ServerFrame::event(ApiEvent::PermissionModeChanged {
            session_id,
            mode,
        })]
    }

    fn error_reply(api_id: u64, code: ErrorCode, message: &str) -> Vec<Outbound> {
        vec![Outbound::Reply(ServerFrame::reply(
            api_id,
            ApiEvent::Error {
                code,
                message: message.to_string(),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            },
        ))]
    }

    /// The last `limit` messages of a session, read from its stored record.
    ///
    /// Content blocks are flattened to their text, which is what a preview
    /// wants: a reader glancing at another session needs the words, not the
    /// tool-call structure around them.
    fn stored_tail(session_id: &str, limit: usize) -> Vec<HistoryMessage> {
        let Some(path) = Self::session_record_path(session_id) else {
            return vec![];
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return vec![];
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return vec![];
        };
        let Some(messages) = value["messages"].as_array() else {
            return vec![];
        };
        messages
            .iter()
            .rev()
            .filter_map(|message| {
                let role = message["role"].as_str()?;
                // Only the conversation: a preview of tool traffic would be
                // noise where the point is to recognise which conversation
                // this is.
                if role != "user" && role != "assistant" {
                    return None;
                }
                if message["display_role"].as_str() == Some("system") {
                    return None;
                }
                let content = flatten_content(&message["content"]);
                let trimmed = content.trim_start();
                if trimmed.starts_with("[System reminder:")
                    || trimmed.starts_with("<system-reminder>")
                {
                    return None;
                }
                let origin = (role == "user").then_some(MessageOrigin::UserTyped);
                (!content.trim().is_empty()).then(|| HistoryMessage {
                    response_stats: None,
                    role: role.to_string(),
                    content,
                    tool: None,
                    origin,
                    visibility: Some(MessageVisibility::Visible),
                })
            })
            .take(limit)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    /// Record the session set the daemon reported, plus any working
    /// directory it mentioned. Kept separate so both the attach probe and an
    /// explicit history request feed the same list.
    fn note_sessions(&mut self, event: &Value) {
        if let Some(all) = event["all_sessions"].as_array() {
            let listed: Vec<String> = all
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect();
            if !listed.is_empty() {
                self.known_sessions = listed;
            }
        }
        if let Some(dir) = event["working_dir"].as_str()
            && let Some(session_id) = event["session_id"].as_str()
        {
            self.session_dirs
                .insert(session_id.to_string(), dir.to_string());
        }
    }

    fn take_simple(&mut self, legacy_id: u64, kind: SimpleKind) -> Option<u64> {
        let index = self
            .pending_simple
            .iter()
            .position(|(id, _, k)| *id == legacy_id && *k == kind)?;
        Some(self.pending_simple.remove(index).1)
    }
}

fn merge_session_infos_with_external(
    native_sessions: Vec<SessionInfo>,
    external_sessions: &[rayucode_base::import::discovery::ExternalSessionSummary],
    sources: Option<&[String]>,
    limit: Option<usize>,
) -> Vec<SessionInfo> {
    use rayucode_base::import::discovery::{
        NativeSessionRecord, merge_with_native_sessions, source_matches_filter,
    };

    let native_records: Vec<NativeSessionRecord> = native_sessions
        .iter()
        .map(|session| NativeSessionRecord {
            session_id: session.session_id.clone(),
            working_dir: session.working_dir.clone(),
            title: session.title.clone(),
            saved: session.saved,
            updated_at_ms: session.updated_at_ms,
            transcript_bytes: session.transcript_bytes,
        })
        .collect();

    let merged_records = merge_with_native_sessions(&native_records, external_sessions);
    let mut out = Vec::with_capacity(merged_records.len());

    for record in merged_records {
        if !source_matches_filter(&record.source, sources) {
            continue;
        }
        let info = if let Some(idx) = record.native_index {
            let mut base = native_sessions[idx].clone();
            base.source = Some(record.source);
            base.external_session_id = record.external_session_id;
            base.external_path = record.external_path;
            base.external_project_name = record.external_project_name;
            base.imported = record.imported;
            base.sync_stale = record.sync_stale;
            if base.working_dir.is_none() {
                base.working_dir = record.working_dir;
            }
            if base.title.is_none() {
                base.title = record.title;
            }
            base
        } else {
            SessionInfo {
                user_connected: false,
                active_products: Vec::new(),
                edit_stats: None,
                session_id: record.session_id,
                parent_session_id: None,
                agent_label: None,
                swarm_status: None,
                working_dir: record.working_dir,
                title: record.title,
                status: "idle".to_string(),
                transcript_bytes: record.transcript_bytes,
                saved: false,
                save_label: None,
                updated_at_ms: record.updated_at_ms,
                last_active_at_ms: record.updated_at_ms,
                archived: false,
                archived_at_ms: None,
                source: Some(record.source),
                external_session_id: record.external_session_id,
                external_path: record.external_path,
                external_project_name: record.external_project_name,
                imported: false,
                sync_stale: false,
            }
        };
        out.push(info);
    }

    out.sort_by(|a, b| {
        b.saved
            .cmp(&a.saved)
            .then_with(|| {
                b.updated_at_ms
                    .unwrap_or(0)
                    .cmp(&a.updated_at_ms.unwrap_or(0))
            })
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    if let Some(limit) = limit {
        // Apply per-source-group budgets so heavy native Rayu histories never
        // crowd out Codex, Claude Code, Antigravity, Cursor, OpenCode, or Pi
        // sessions from the unified listing. When a caller explicitly filters
        // out native `rayu`, each requested external source gets the full `limit`.
        let include_native_rayu =
            sources.is_none_or(|filter| source_matches_filter("rayu", Some(filter)));
        let external_bucket_limit = if include_native_rayu {
            limit.min(100)
        } else {
            limit
        };
        let mut kept_by_bucket: BTreeMap<&'static str, usize> = BTreeMap::new();
        out.retain(|session| {
            if session.saved || session.user_connected {
                return true;
            }
            let bucket = match session.source.as_deref().unwrap_or("rayu") {
                "claude_code" | "claude_desktop" => "claude",
                "codex" | "codex_desktop" => "codex",
                "cursor" => "cursor",
                "opencode" => "opencode",
                "pi" => "pi",
                "antigravity" => "antigravity",
                _ => "rayu",
            };
            let cap = if bucket == "rayu" {
                limit
            } else {
                external_bucket_limit
            };
            let count = kept_by_bucket.entry(bucket).or_insert(0);
            if *count < cap {
                *count += 1;
                true
            } else {
                false
            }
        });
    }

    out
}

fn external_summary_to_session_info(
    summary: &rayucode_base::import::discovery::ExternalSessionSummary,
) -> SessionInfo {
    let imported_exists =
        BridgeState::session_record_path(&summary.imported_session_id).is_some_and(|p| p.is_file());
    let local_updated_ms = if imported_exists {
        BridgeState::session_modified_ms(&summary.imported_session_id).map(|ms| ms as i64)
    } else {
        None
    };
    let sync_stale = local_updated_ms.is_some_and(|local_ms| summary.updated_at_ms > local_ms);
    let session_id = if imported_exists {
        summary.imported_session_id.clone()
    } else {
        format!("{}:{}", summary.source, summary.external_session_id)
    };
    SessionInfo {
        user_connected: false,
        active_products: Vec::new(),
        edit_stats: None,
        session_id,
        parent_session_id: None,
        agent_label: None,
        swarm_status: None,
        working_dir: summary.working_dir.clone(),
        title: Some(summary.title.clone()),
        status: "idle".to_string(),
        transcript_bytes: summary.transcript_bytes,
        saved: false,
        save_label: None,
        updated_at_ms: local_updated_ms.or(Some(summary.updated_at_ms)),
        last_active_at_ms: local_updated_ms.or(Some(summary.updated_at_ms)),
        archived: false,
        archived_at_ms: None,
        source: Some(summary.source.clone()),
        external_session_id: Some(summary.external_session_id.clone()),
        external_path: Some(summary.external_path.clone()),
        external_project_name: summary.external_project_name.clone(),
        imported: imported_exists,
        sync_stale,
    }
}

/// Handle `ApiRequest::ListExternalProjects` locally (safe to run via `spawn_blocking`).
pub fn list_external_projects_reply(api_id: u64, request: &Value) -> ServerFrame {
    let source = request
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Opt-in sources (Antigravity) are only listed when the client names them.
    let requested = source.map(|s| vec![s.to_string()]);
    let sources = rayucode_base::import::discovery::api_default_source_filter(requested.as_deref());

    let projects = rayucode_base::import::discovery::list_external_projects_for_sources(
        rayucode_base::import::discovery::DEFAULT_EXTERNAL_SCAN_LIMIT,
        Some(&sources),
    )
    .into_iter()
    .map(|project| {
        let project_key = project
            .working_dir
            .as_deref()
            .unwrap_or(project.project_name.as_str());
        ExternalProjectInfo {
            id: format!("{}:{project_key}", project.source),
            source: project.source,
            name: project.project_name,
            working_dir: project.working_dir,
            session_count: project.session_count,
            updated_at_ms: project.latest_updated_at_ms,
            sessions: project
                .sessions
                .iter()
                .map(external_summary_to_session_info)
                .collect(),
        }
    })
    .collect();

    ServerFrame::reply(api_id, ApiEvent::ExternalProjects { projects })
}

/// Handle `ApiRequest::ImportExternalSessions` locally (safe to run via `spawn_blocking`).
pub fn import_external_sessions_reply(api_id: u64, request: &Value) -> ServerFrame {
    let Ok(rayucode_harness_api::ApiRequest::ImportExternalSessions {
        items,
        force_resync,
        fork_on_conflict,
    }) = serde_json::from_value::<rayucode_harness_api::ApiRequest>(request.clone())
    else {
        return ServerFrame::reply(
            api_id,
            ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                message: "Invalid import_external_sessions request".to_string(),
                detail_code: None,
                model_code: None,
                request_url: None,
                retry_after_secs: None,
                notice: None,
            },
        );
    };

    let discovery_items: Vec<rayucode_base::import::discovery::ImportExternalItem> = items
        .into_iter()
        .map(
            |item| rayucode_base::import::discovery::ImportExternalItem {
                source: item.source,
                external_session_id: item.external_session_id,
                external_path: item.external_path,
            },
        )
        .collect();

    let outcome = rayucode_base::import::discovery::import_external_sessions(
        &discovery_items,
        force_resync,
        fork_on_conflict,
    );

    let sessions: Vec<SessionInfo> = outcome
        .sessions
        .into_iter()
        .map(|record| {
            let session_id = record.session.id.clone();
            let updated_at_ms = Some(record.session.updated_at.timestamp_millis());
            SessionInfo {
                user_connected: false,
                active_products: Vec::new(),
                edit_stats: None,
                transcript_bytes: BridgeState::transcript_bytes(&session_id),
                saved: record.session.saved,
                save_label: record.session.save_label.clone(),
                updated_at_ms,
                last_active_at_ms: record
                    .session
                    .last_active_at
                    .map(|dt| dt.timestamp_millis())
                    .or(updated_at_ms),
                working_dir: record.session.working_dir.clone(),
                title: record
                    .session
                    .custom_title
                    .clone()
                    .or_else(|| record.session.title.clone()),
                status: "idle".to_string(),
                parent_session_id: None,
                agent_label: None,
                swarm_status: None,
                archived: false,
                archived_at_ms: None,
                source: Some(record.source),
                external_session_id: Some(record.external_session_id),
                external_path: Some(record.external_path),
                external_project_name: record.external_project_name,
                imported: true,
                sync_stale: false,
                session_id,
            }
        })
        .collect();

    let skipped: Vec<ImportSkipInfo> = outcome
        .skipped
        .into_iter()
        .map(|item| ImportSkipInfo {
            source: item.source,
            external_session_id: item.external_session_id,
            reason: item.reason.as_str().to_string(),
            message: item.message.unwrap_or_default(),
            existing_session_id: item.existing_session_id,
        })
        .collect();

    ServerFrame::reply(
        api_id,
        ApiEvent::ExternalSessionsImported { sessions, skipped },
    )
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "user_response_capability_tests.rs"]
mod user_response_capability_tests;

#[path = "translate/session_files.rs"]
mod session_files;
