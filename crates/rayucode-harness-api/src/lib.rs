//! Stable, versioned client API for the RayuCode harness (agent runtime).
//!
//! This crate defines the *public* boundary between the harness and any UI
//! (TUI, desktop, web, scripts). It is deliberately smaller than the internal
//! `rayucode-protocol`: only curated, stable surface lives here.
//!
//! Design rules (see `docs/ECOSYSTEM.md` and `docs/MULTI_PRODUCT_ARCHITECTURE.md`):
//! - Every frame is one JSON object on one line (NDJSON).
//! - Every frame carries `v`, the protocol major version.
//! - Clients must ignore unknown fields and skip unknown event kinds
//!   (both enums carry an `Unknown` catch-all via `#[serde(other)]`-style
//!   fallback on deserialization).
//! - Additive changes bump `API_VERSION_MINOR`; breaking changes bump
//!   `API_VERSION_MAJOR` and must be negotiated in the handshake.

pub use rayucode_tool_types::questions::{
    QUESTION_CAPABILITY, Question, QuestionAnswer, QuestionCloseReason, QuestionOption,
    QuestionResponse,
};

use serde::{Deserialize, Serialize};

mod capabilities_config;
mod client;
mod edit_stats;
mod events;
pub use capabilities_config::*;
pub use edit_stats::{
    SessionEditStats, enrich_sessions_from_edit_stats, enrich_sessions_from_local_edit_stats,
    record_session_edit,
};
mod phone;
pub use phone::{PairedPhone, PhoneAsking, PhoneCode, PhoneStatus};
mod requests;
mod runtime_commands;
pub use runtime_commands::{RuntimeCommand, RuntimeCommandOutput};
mod sockets;
mod swarm_metadata;

pub use client::{FrameError, HarnessClient, read_frame, write_frame};
pub use events::*;
pub use rayucode_applet_types;
pub use rayucode_session_types::{
    FileChangeActionKind, FileChangeActionResponse, FileChangeConflict, FileChangeDiffPayload,
    FileChangeEntrySummary, FileChangeHunk, FileChangeKind, FileChangeStatus, FileChangesSnapshot,
    MICRO_CREDITS_PER_CREDIT, RayuCreditsAccumulator, RayuRequestCharge, TurnNotice,
    TurnNoticeSeverity, TurnStopReason, format_model_fallback_notice, format_rayu_credits,
    format_rayu_credits_exact, rayu_credits, rayu_credits_label, rayu_credits_tooltip,
};
pub use rayucode_side_panel_types::{
    SidePanelPage, SidePanelPageFormat, SidePanelPageSource, SidePanelSnapshot,
};
pub use rayucode_usage_types::{ModelUsage, compare_model_usage};
pub use requests::*;
pub use sockets::{
    api_socket_path, legacy_socket_path, runtime_dir, shared_api_socket_path,
    shared_legacy_socket_path, shared_runtime_dir,
};
pub use swarm_metadata::{
    enrich_sessions_from_local_swarm_state, enrich_sessions_from_swarm_state,
};

#[cfg(test)]
#[path = "harness_api_tests/schema_snapshot.rs"]
mod schema_snapshot_tests;

#[cfg(test)]
#[path = "harness_api_tests/capability_coverage.rs"]
mod capability_coverage_tests;

/// Protocol major version. Breaking changes only.
pub const API_VERSION_MAJOR: u32 = 1;
/// Protocol minor version. Additive changes.
///
/// - 17: `product_isolation` and `product:<id>` capabilities; `--product`;
///   `external_sessions_antigravity`; session-scoped permission modes.
/// - 18: `model_access_governance` capability; optional `ModelRouteInfo.access`
///   governance metadata and structured `ApiEvent::Error.{detail_code, model_code, request_url}`.
/// - 19: `model_route_presentation` capability and optional model picker label/detail.
/// - 20: `persistent_control_stream` and `history_pagination` capabilities; optional
///   `ListSessions.force_refresh`, `GetHistory.{limit, before_index}`, and
///   `History.{has_more, next_before_index, total_messages}`.
/// - 21: `shared_daemon_v1`, `multi_product_sessions`, and `upgrade_runtime_v1`
///   capabilities; optional `Hello.product`, `SessionInfo.active_products`,
///   `ApiEvent::PeerUserMessage`, `ApiRequest::UpgradeRuntime`, and
///   `ApiEvent::UpgradeRuntimeResult`.
/// - 22: `subagent_default_v1` capability; unified single subagent default
///   decision metadata (`decision`/`subagent_decision`/`legacy_conflict`) on
///   existing `agents`/`subagent_model` runtime commands and `/agent` alias.
/// - 23: `project_init_v1` capability; additive `RuntimeCommand::Init` (`"init"`)
///   and curated `/init` command descriptor supporting `--deep`, `--refresh`,
///   `--force`, `--dry-run`, and `--status`.
/// - 24: `compaction_outcome_v1` capability; additive `ApiEvent::CompactionEnded`
///   telling when and how a compaction ended.
/// - 25: `context_usage_v1` capability; `RuntimeCommand::Context` with the
///   argument `usage` answers with just the sizes, also during a turn; additive
///   `RuntimeCommand::Autocompact` and optional `ApiRequest::Compact.instructions`.
/// - 26: `phone_v1` capability; additive `RuntimeCommand::Phone`, answered with
///   a [`PhoneStatus`].
pub const API_VERSION_MINOR: u32 = 26;

/// Envelope wrapping every client-to-server frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientFrame {
    /// Protocol major version.
    pub v: u32,
    /// Client-chosen id echoed in acks/replies. Monotonic per connection.
    pub id: u64,
    #[serde(flatten)]
    pub request: ApiRequest,
}

/// Envelope wrapping every server-to-client frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerFrame {
    /// Protocol major version.
    pub v: u32,
    /// The request id this frame replies to, if any. Streaming events that
    /// are not direct replies omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    /// Monotonic per-session stream sequence number, when supplied by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// Active turn correlation identifier, when supplied by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(flatten)]
    pub event: ApiEvent,
}

impl ClientFrame {
    pub fn new(id: u64, request: ApiRequest) -> Self {
        Self {
            v: API_VERSION_MAJOR,
            id,
            request,
        }
    }
}

impl ServerFrame {
    pub fn event(event: ApiEvent) -> Self {
        Self {
            v: API_VERSION_MAJOR,
            reply_to: None,
            seq: None,
            turn_id: None,
            event,
        }
    }

    pub fn reply(reply_to: u64, event: ApiEvent) -> Self {
        Self {
            v: API_VERSION_MAJOR,
            reply_to: Some(reply_to),
            seq: None,
            turn_id: None,
            event,
        }
    }

    pub fn with_turn_meta(mut self, seq: Option<u64>, turn_id: Option<String>) -> Self {
        self.seq = seq;
        self.turn_id = turn_id;
        self
    }
}
