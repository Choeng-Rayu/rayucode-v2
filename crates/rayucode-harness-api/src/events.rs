//! Server-to-client events: replies and streaming.

pub use rayucode_session_types::{MODEL_ROUTE_PRESENTATION_CAPABILITY, ModelRoutePresentation};
use serde::{Deserialize, Serialize};

/// Curated event surface. Internally-tagged on `"ev"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum ApiEvent {
    /// Handshake accepted. Sent in reply to `Hello`.
    HelloOk {
        version: u32,
        /// Server name and version, e.g. "rayu/0.55.1".
        server: String,
        /// Optional capability strings for additive feature discovery.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
    },

    /// Generic success acknowledgment for requests without a richer reply.
    Ok,

    /// Reply to a runtime command. Not a transcript message or model output.
    RuntimeCommandResult {
        session_id: String,
        command: crate::RuntimeCommand,
        data: serde_json::Value,
        message: String,
    },

    /// Request failed.
    Error {
        code: ErrorCode,
        message: String,
        /// Optional domain-specific refusal code (e.g. `model_access_request_required`,
        /// `weekly_limit`, `period_limit`, `daily_turn_limit`). Omitted for ordinary errors.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail_code: Option<String>,
        /// Optional model code associated with a model-access or plan refusal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_code: Option<String>,
        /// Optional actionable HTTPS URL associated with a refusal or limit notice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_url: Option<String>,
        /// Optional retry-after seconds for short transient rate/capacity limits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_secs: Option<u64>,
        /// Optional structured usage-limit or error notice carried end-to-end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<Box<crate::TurnNotice>>,
    },

    /// Reply to `ListSessions`.
    Sessions { sessions: Vec<SessionInfo> },

    /// Reply to `ListExternalProjects`.
    ExternalProjects { projects: Vec<ExternalProjectInfo> },

    /// Reply to `ImportExternalSessions`.
    ExternalSessionsImported {
        sessions: Vec<SessionInfo>,
        #[serde(default)]
        skipped: Vec<ImportSkipInfo>,
    },

    /// Reply to `CreateSession` / `AttachSession`.
    Attached { session: SessionInfo },

    /// Reply to `ForkSession`.
    SessionForked { session: SessionInfo },

    /// Reply to `GetHistory`.
    History {
        session_id: String,
        messages: Vec<HistoryMessage>,
        /// Images anchored to user prompts or tool calls in this transcript.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<RenderedImage>,
        /// True when older messages exist before this slice.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        has_more: bool,
        /// Exclusive 0-based index to pass as `before_index` to load the next older page
        /// (also equals the 0-based start offset of `messages[0]` in the full transcript).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_before_index: Option<usize>,
        /// Total rendered messages in the full session transcript, when paged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_messages: Option<usize>,
    },

    /// Reply to `GetCapabilities`: live engine commands, permission modes, and feature flags.
    Capabilities {
        commands: Vec<crate::CommandDescriptor>,
        permission_modes: Vec<crate::PermissionModeDescriptor>,
        features: Vec<crate::FeatureFlagDescriptor>,
    },

    /// Reply to `GetConfig` / `PatchConfig`: canonical `~/.rayu/config.toml` snapshot and schema.
    ConfigState {
        path: String,
        sections: Vec<String>,
        values: serde_json::Map<String, serde_json::Value>,
        schema: Vec<crate::ConfigFieldSchema>,
    },

    /// Broadcast whenever curated keys in `~/.rayu/config.toml` change via `PatchConfig`.
    ConfigChanged {
        changed_keys: Vec<String>,
        #[serde(default)]
        requires_restart: bool,
        values: serde_json::Map<String, serde_json::Value>,
    },

    /// Reply to `Ping`.
    Pong,

    // --- Streaming events (carry session_id, not tied to a request id) ---
    /// Assistant text delta.
    TextDelta {
        session_id: String,
        text: String,
        /// Stream correlation id, not a persisted history message id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },

    /// Assistant message text ended. Reasoning alone is not a boundary.
    TextDone {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
    },

    /// Replace previously streamed text for this message, including rollback.
    /// An empty replacement retracts the message, even after TextDone.
    TextReplace {
        session_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },

    /// Model reasoning delta (render dim/italic; safe to ignore).
    ReasoningDelta { session_id: String, text: String },

    /// Reasoning finished for the current step.
    ReasoningDone {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_secs: Option<f64>,
    },

    /// Effective tool inventory, in reply to `ListTools`.
    Tools {
        session_id: String,
        tools: Vec<crate::SessionToolDefinition>,
    },

    /// Custom tool execution requested from the owning client.
    ToolCall {
        session_id: String,
        call_id: String,
        name: String,
        input: serde_json::Value,
    },

    /// A tool name is known, even if no argument bytes have arrived yet.
    /// Parallel calls may start before earlier calls finish streaming input.
    ToolStart {
        session_id: String,
        call_id: String,
        name: String,
    },
    /// Incremental, potentially incomplete JSON. A nonempty `call_id` identifies
    /// the call independently of event interleaving. Empty IDs are legacy input
    /// for the most recently started call.
    ToolInputDelta {
        session_id: String,
        call_id: String,
        delta: String,
    },
    ToolExec {
        session_id: String,
        call_id: String,
        name: String,
    },
    ToolDone {
        session_id: String,
        call_id: String,
        name: String,
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },

    /// Images the model just received from a tool result or image generator.
    /// Clients should render these at their transcript anchor immediately.
    SidePaneImages {
        session_id: String,
        images: Vec<RenderedImage>,
    },

    /// Complete session-scoped Markdown side-panel state. Replace the previous
    /// snapshot, including when pages is empty. Sent live and during attachment
    /// hydration, possibly before `Attached`. Subscribe before attaching.
    SidePanelState {
        session_id: String,
        snapshot: crate::SidePanelSnapshot,
    },

    /// Complete set of agent-mounted applet instances for a session. Replace
    /// the previous snapshot, including when empty. Sent live and during
    /// attachment hydration, like `SidePanelState`.
    AppletState {
        session_id: String,
        snapshot: rayucode_applet_types::AgentApplets,
    },

    /// Complete session-scoped snapshot of tracked file changes for review UIs.
    /// Replace the previous snapshot, including when `files` is empty. Sent live
    /// on edits, during attachment hydration, and in reply to `GetFileChanges`.
    FileChangesState {
        session_id: String,
        snapshot: crate::FileChangesSnapshot,
    },

    /// Reply to `GetFileChangeDiff`: full uncapped diff payload for one tracked file.
    FileChangeDiff {
        session_id: String,
        diff: crate::FileChangeDiffPayload,
    },

    /// Reply to `FileChangeAction`: structured result with updated snapshot and any conflicts.
    FileChangeActionResult {
        session_id: String,
        response: crate::FileChangeActionResponse,
    },

    /// Usage for the latest provider call, not cumulative session or turn totals.
    /// Input/cache accounting is provider-specific: Anthropic reports cache
    /// reads and writes separately, while OpenAI includes cache reads in input.
    TokenUsage {
        session_id: String,
        input: u64,
        output: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_input: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_creation_input: Option<u64>,
        /// Authoritative effective context budget, when supplied by the daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_budget: Option<usize>,
    },

    /// Settled Rayu gateway credits charged for the latest provider call and
    /// cumulative total for the active turn so far. Omitted for BYOK providers
    /// and older gateways that do not publish request charges.
    RayuCredits {
        session_id: String,
        /// Credits charged for the latest provider request.
        credits: f64,
        /// Exact accumulated credits charged across the current turn so far.
        turn_credits: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        billable_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_per_credit: Option<u64>,
    },

    /// The Rayu gateway automatically fell back to an equivalent-capability model
    /// because the requested model was temporarily unavailable. Informational only;
    /// does not mutate the user's selected default model.
    ModelFallback {
        session_id: String,
        requested_model: String,
        served_model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        served_model_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Ready-to-display user notification.
        message: String,
    },

    /// A session context override changed, including its resolved budget.
    ContextCapChanged {
        session_id: String,
        max_context_tokens: Option<usize>,
        effective_budget: usize,
    },

    /// The provider request that just completed missed the KV (prompt) cache:
    /// a meaningful part of the previously cached prefix had to be resent.
    /// Follows the request's `TokenUsage`. `harness_caused` misses (the
    /// harness mutated the prefix) should be rendered prominently; switches
    /// and expiry are informational.
    KvCacheMiss {
        session_id: String,
        /// Stable snake_case id, e.g. `prefix_changed`, `expired`.
        reason: String,
        harness_caused: bool,
        missed_tokens: u64,
        expected_tokens: u64,
        read_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        documented_cause: Option<String>,
        /// Ready-to-display one-line summary.
        message: String,
    },

    /// An abnormal stop, never emitted for natural completion. This precedes
    /// TurnDone (and Error for failures). Render as status, not assistant text.
    /// Transport loss alone does not establish a Crash.
    TurnStopped {
        session_id: String,
        reason: crate::TurnStopReason,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_stop_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<Box<crate::TurnNotice>>,
    },

    /// The turn finished; the agent is idle.
    TurnDone {
        session_id: String,
        /// Soft interrupts still queued and not seen by this turn. Present only
        /// when nonzero and the bridge advertises `soft_interrupt_ids`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_soft_interrupts: Option<u32>,
    },

    /// Queued soft interrupts were delivered to the model. Everything the
    /// model writes after this event is written having seen them, and any
    /// interrupt still queued has not been seen yet.
    ///
    /// Emitted in stream order: after the last `tool_done` of the batch and
    /// before the first output of the response that sees the messages.
    SoftInterruptInjected {
        session_id: String,
        /// Ids from `soft_interrupt.client_id`, in queue order. Several queued
        /// messages are delivered as one user message. Empty when none of the
        /// delivered messages carried an id.
        #[serde(default)]
        client_ids: Vec<String>,
        /// `B` (turn would have ended), `C` (urgent, between tools), `D`
        /// (after all tools), or `turn_start` (sent while idle, so it started
        /// a new turn).
        point: String,
        /// Tools skipped by an urgent interrupt at point C.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tools_skipped: Option<u32>,
        /// `system` or `background_task` for daemon-originated injections.
        /// Absent for user messages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_role: Option<String>,
    },

    /// Reply to `CancelSoftInterrupts` with `client_ids`.
    SoftInterruptsCancelled {
        /// Ids removed before delivery.
        cancelled: Vec<String>,
        /// Ids that were not queued: already delivered, or never queued.
        not_queued: Vec<String>,
    },

    /// Reply to `BackgroundTool`.
    BackgroundToolResult {
        /// Whether a running tool call was moved to the background.
        moved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_name: Option<String>,
    },

    /// The daemon requests that its external operator decide when to run the
    /// session. Emitted only when external wake ownership is configured.
    WakeRequested {
        session_id: String,
        reason: String,
        notification: String,
    },

    /// A background task the agent is waiting on reported progress, or
    /// finished.
    ///
    /// The daemon already tracks percent/counts for backgrounded work (a long
    /// build, a test sweep, a swarm plan) and pushes it to its own UI, which
    /// draws a bar. Forwarding it as a typed event means any API client can
    /// draw the same bar instead of leaving the user with a spinner that says
    /// only "still working".
    BackgroundProgress {
        session_id: String,
        /// The `bg` task id, so a client can key one bar per task.
        task_id: String,
        /// Human label for the work, e.g. `bash` or `Model list refresh`.
        label: String,
        /// Completion fraction 0..=100, when the task reports one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        percent: Option<f32>,
        /// One-line status, e.g. `42% · Running tests`.
        summary: String,
        /// The task ended: clients should retire its bar.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        done: bool,
    },

    /// Live swarm member and in-process subagent status push for the attached
    /// session. Emitted whenever swarm membership or worker telemetry updates
    /// so UIs can render real-time progress without polling.
    SwarmStatus {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        swarm_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        members: Vec<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        subagents: Vec<serde_json::Value>,
    },

    /// Live inter-agent swarm message, broadcast, channel post, or automatic
    /// worker completion report delivered to the attached session.
    SwarmMessage {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        swarm_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        kind: String,
        from_session: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tldr: Option<String>,
        message: String,
        timestamp_ms: u64,
    },

    /// The agent accepted a user message: it is in the session's queue and
    /// will be processed. Sent once per `SendMessage` that the daemon acks.
    ///
    /// Distinct from the request-level `Ok`: `Ok` only says the bridge parsed
    /// the frame, while this says the agent itself has the message. A client
    /// that shows "sent" versus "acknowledged" needs the second fact, and
    /// without it the only proof a message landed is the reply, which can be
    /// minutes away.
    MessageAccepted { session_id: String },

    QuestionRequest {
        session_id: String,
        request_id: String,
        tool_call_id: String,
        questions: Vec<crate::Question>,
    },

    QuestionClosed {
        session_id: String,
        request_id: String,
        reason: crate::QuestionCloseReason,
    },

    /// The harness needs a permission decision from the user.
    PermissionRequest {
        session_id: String,
        request_id: String,
        tool_name: String,
        description: String,
        /// Optional risk tier classification (`"safe"`, `"bounded"`, `"confirm"`, or `"catastrophic"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        risk_tier: Option<String>,
    },

    /// The active local permission mode for the attached session changed.
    PermissionModeChanged {
        session_id: String,
        mode: crate::PermissionMode,
    },

    /// Recovery intent from attachment history, emitted at most once per attach.
    /// May precede `Attached`. Subscribe to events before attaching. The client
    /// decides whether to send the continuation; the bridge never sends it.
    /// Ordinary history refreshes, empty histories, and active turns do not emit it.
    SessionRecovery {
        session_id: String,
        continuation_message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reconnect_notice: Option<String>,
    },

    /// Session-level status change (idle, generating, tool_running, ...).
    SessionStatus {
        session_id: String,
        status: String,
        /// Soft interrupts queued and not yet delivered, on the snapshot
        /// statuses sent after attach or reconnect. Absent when unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_soft_interrupts: Option<u32>,
    },

    /// Provider request lifecycle. The value uses the daemon's stable display
    /// vocabulary, for example `connecting`, `sending request`, `waiting for
    /// response`, `streaming`, or `retrying (2/4)`.
    ///
    /// This is separate from `SessionStatus`: a session can be `generating`
    /// throughout all of these phases, while clients need the finer progress to
    /// avoid looking stuck before the model emits its first token.
    ConnectionPhase { session_id: String, phase: String },

    /// The provider and model serving the attached session.
    ///
    /// Sent unsolicited after attach, and again whenever the model changes, so
    /// a client can show which model it is talking to without polling.
    ModelInfo {
        session_id: String,
        /// Provider name, e.g. `anthropic`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// Model id, e.g. `claude-sonnet-4-20250514`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Reasoning effort, e.g. `high`, for providers that expose it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_effort: Option<String>,
        /// Credential the session bills against, as resolved by the daemon:
        /// `oauth` or `api_key`. `None` when the provider has no such split
        /// or the daemon did not report it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_method: Option<String>,
        /// Label of the OAuth account the session's requests are routed to,
        /// as chosen by the daemon's account router. Never a credential.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_label: Option<String>,
    },

    /// Reply to `ListModels`: the models this session can switch to.
    Models {
        session_id: String,
        /// Model ids, in the daemon's preferred order.
        models: Vec<String>,
        /// The model currently serving the session, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current: Option<String>,
    },

    /// Provider/runtime identity and every route the daemon currently exposes.
    RuntimeInfo {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Reasoning effort, e.g. `high`, for providers that expose it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_effort: Option<String>,
        /// Credential the session bills against (`oauth` or `api_key`), as
        /// resolved by the daemon. Clients must prefer this over guessing
        /// from `routes`, where one model can have both an OAuth and an API
        /// key route.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_method: Option<String>,
        /// Label of the OAuth account the session's requests are routed to,
        /// as chosen by the daemon's account router. Never a credential.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_label: Option<String>,
        routes: Vec<ModelRouteInfo>,
    },

    /// An API-key credential was persisted or removed.
    CredentialUpdated { provider: String, configured: bool },

    /// Reply to `ReadFile`.
    FileContent {
        session_id: String,
        path: String,
        content: String,
        size: u64,
        truncated: bool,
    },

    /// Reply to `FindFiles`.
    Files {
        session_id: String,
        paths: Vec<String>,
    },

    /// Reply to `SearchText`.
    TextMatches {
        session_id: String,
        matches: Vec<TextMatch>,
    },

    /// Reply to `FileStatus`.
    FileStatus {
        session_id: String,
        path: String,
        exists: bool,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modified_ms: Option<u64>,
    },

    /// Reply to `GetTodoState`.
    TodoState {
        session_id: String,
        state: rayucode_todo_policy::TodoSnapshot,
    },

    /// Reply to `Compact`: compaction was scheduled.
    ///
    /// Compaction is not synchronous. The daemon summarizes at the next safe
    /// point rather than interrupting a turn mid-flight, so this confirms the
    /// request was accepted, not that the transcript has already shrunk. With
    /// `compaction_outcome_v1`, `CompactionEnded` follows when it is over.
    Compacted {
        session_id: String,
        /// Human-readable status, e.g. why compaction was refused.
        message: String,
    },

    /// A compaction ended (v1.24): one asked for with `Compact`, or an
    /// automatic one. Every client attached to the session gets it.
    CompactionEnded {
        session_id: String,
        /// `false`: the summary was not used and the conversation is unchanged.
        succeeded: bool,
        /// `"manual"`, or what started it automatically, e.g. `"reactive"`.
        trigger: String,
        /// Estimated context size before and after.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pre_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_tokens: Option<u64>,
        /// Ready-to-display one-line result, with the reason of a failure.
        message: String,
    },

    /// A session's title changed, whether set by a client or generated.
    SessionRenamed {
        session_id: String,
        /// The explicit title, absent when it was cleared.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// What a client should display, generated when no title is set.
        display_title: String,
    },

    /// Another UI attached to the same live session sent a user prompt (v1.21).
    PeerUserMessage {
        session_id: String,
        content: String,
        /// Canonical product of the peer UI that sent the prompt (`"cli"`,
        /// `"desktop"`, `"vscode"`), when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        product: Option<String>,
    },

    /// Reply to `UpgradeRuntime` (v1.21).
    UpgradeRuntimeResult {
        /// `"upgrading"`, `"busy"`, `"unchanged"`, `"invalid"`, `"unsupported"`,
        /// or `"failed"`.
        status: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },

    /// Forward-compatibility catch-all: clients must skip this silently.
    #[serde(other)]
    Unknown,
}

impl ApiEvent {
    /// Construct a plain [`ApiEvent::Error`] without domain-specific metadata.
    pub fn plain_error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
            detail_code: None,
            model_code: None,
            request_url: None,
            retry_after_secs: None,
            notice: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnsupportedVersion,
    UnknownRequest,
    UnknownSession,
    InvalidRequest,
    Busy,
    Unsupported,
    AuthRequired,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionInfo {
    /// A non-headless user client is connected in the source daemon right now.
    /// Independent of lifecycle `status`, processing, and this API connection.
    /// False when unavailable from an older daemon.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_connected: bool,
    /// Canonical products currently attached to this live session (`"cli"`,
    /// `"desktop"`, `"vscode"`). Empty when no interactive UI is attached or
    /// when talking to a pre-v1.21 daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_products: Vec<String>,
    /// Cumulative built-in file-tool changes. Absent when unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_stats: Option<crate::SessionEditStats>,
    pub session_id: String,
    /// Swarm owner this agent reports to, not the transcript's fork parent.
    /// Absent for ordinary sessions and user-created forks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Stable task/role label assigned when spawning or assigning a swarm agent.
    /// Separate from `title`, which remains the user's canonical display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
    /// Last persisted swarm lifecycle status (for example `running`, `ready`,
    /// `completed`, or `failed`). When the swarm is gone, how the agent's own
    /// chat ended (`closed`, `crashed`). Independent of this connection's
    /// `status`. Clients should tolerate new status strings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// The effective persisted display title. A custom rename takes precedence
    /// over the generated or imported title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: String,
    /// Size of the session's stored record, in bytes.
    ///
    /// A cheap, monotonic proxy for "how much conversation is in here": a
    /// client can size or sort by it without fetching every transcript, which
    /// is the difference between an instant overview and one that stalls on a
    /// dozen history requests. Approximate by design; `None` when the server
    /// could not determine it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_bytes: Option<u64>,
    /// Whether the user pinned/saved this session. Saved sessions sort before
    /// ordinary sessions in every first-party session picker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub saved: bool,
    /// Optional label given with `/save <label>`. Pickers display and search it
    /// alongside the title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_label: Option<String>,
    /// Persisted transcript update time, used for newest-first ordering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    /// Most recent active-process timestamp when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at_ms: Option<i64>,
    /// Archived sessions are hidden from the default list but never deleted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at_ms: Option<u64>,
    /// Origin coding agent for this session (`"rayu"`, `"claude_code"`,
    /// `"claude_desktop"`, `"codex"`, `"codex_desktop"`, `"cursor"`,
    /// `"opencode"`, `"pi"`, `"antigravity"`). Absent on older servers.
    /// `"antigravity"` (v1.17, capability `external_sessions_antigravity`) is
    /// only returned when the client names it in `sources`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Native session identifier inside an external coding agent's store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_session_id: Option<String>,
    /// Filesystem path to the external transcript or metadata record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_path: Option<String>,
    /// Project or workspace display name reported by the external tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_project_name: Option<String>,
    /// Whether this external session is already materialized into Rayu's local store.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
    /// True when the external transcript file has newer edits than the local imported snapshot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExternalProjectInfo {
    pub id: String,
    pub source: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub session_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportSkipInfo {
    pub source: String,
    pub external_session_id: String,
    pub reason: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_session_id: Option<String>,
}

/// Governance & access policy metadata attached to a hosted `ModelRouteInfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelAccessInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_policy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelRouteInfo {
    pub model: String,
    pub provider: String,
    pub api_method: String,
    pub available: bool,
    pub detail: String,
    /// Picker copy. Selection still uses the model, provider, and API method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<ModelRoutePresentation>,
    /// Tracked turns and prior picker selections, when supplied by the runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::ModelUsage>,
    /// Reasoning effort stops supported by this route (excluding TUI-only `swarm*` sentinels).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_efforts: Vec<String>,
    /// Default reasoning effort for this route, when supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Effective context window in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Per-model access/policy governance metadata when supplied by the runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ModelAccessInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextMatch {
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub preview: String,
}

/// Durable usage for one user turn, summed across its assistant/tool rounds.
/// Input is the raw provider-reported count, not normalized across providers.
/// Cache reads may be included in input (OpenAI) or separate (Anthropic).
/// Missing telemetry is unknown, not zero. Counts are absent if any assistant
/// round lacks that metric. This is not a session total or a billing estimate.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ResponseStats {
    /// Whole-turn wall-clock seconds, including tools. Currently not persisted,
    /// so restored history leaves this absent. Never inferred from tool timings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    /// Total Rayu gateway credits charged across all requests of this turn.
    /// Absent for non-Rayu providers and older gateways/sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rayu_credits: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryMessage {
    /// Present only on the final visible assistant row of a completed stored
    /// user turn. Tool-only intermediate rounds contribute to these totals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_stats: Option<ResponseStats>,
    /// "user" | "assistant" | "tool".
    pub role: String,
    pub content: String,
    /// On "tool" rows: the call this result answers, so clients can rebuild
    /// tool cards after a reload. `content` is the tool output. Absent from
    /// older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<HistoryTool>,
    /// Provenance of the message (user-typed vs synthetic engine-internal prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::MessageOrigin>,
    /// Whether thin clients should display or hide this row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<crate::MessageVisibility>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryTool {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub input: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderedImageSource {
    UserInput,
    ToolResult { tool_name: String },
    Other { role: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderedImageAnchor {
    ToolCall { id: String },
    UserPrompt { ordinal: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenderedImage {
    pub media_type: String,
    pub data: String,
    pub label: Option<String>,
    pub source: RenderedImageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<RenderedImageAnchor>,
    /// Insert before this zero-based entry in the accompanying History.messages
    /// array (including hidden/system/tool rows). Its length means append.
    /// Set for restored tool images, whose tool-call row may not be exposed by
    /// a client. Absent on live events and older servers. Preserve vector order
    /// for multiple images at the same boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_message_index: Option<usize>,
}

#[cfg(test)]
mod image_history_tests {
    use super::*;

    #[test]
    fn image_history_boundary_is_optional_and_round_trips() {
        let legacy = serde_json::json!({"media_type": "image/png", "data": "bytes", "label": null,
            "source": {"kind": "tool_result", "tool_name": "read"}, "anchor": {"kind": "tool_call", "id": "read-1"}});
        let mut image: RenderedImage = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(image.history_message_index, None);
        assert_eq!(serde_json::to_value(&image).unwrap(), legacy);
        for boundary in [0, 3] {
            image.history_message_index = Some(boundary);
            let encoded = serde_json::to_value(&image).unwrap();
            assert_eq!(encoded["history_message_index"], boundary);
            assert_eq!(
                serde_json::from_value::<RenderedImage>(encoded).unwrap(),
                image
            );
        }
    }
}

#[cfg(test)]
mod response_stats_tests {
    use super::*;

    #[test]
    fn history_response_stats_are_backward_compatible_and_optional() {
        let old = serde_json::json!({"role":"assistant","content":"answer"});
        let message: HistoryMessage = serde_json::from_value(old.clone()).unwrap();
        assert!(message.response_stats.is_none());
        assert_eq!(serde_json::to_value(message).unwrap(), old);
        let new = serde_json::json!({"role":"assistant","content":"answer",
            "response_stats":{"input_tokens":0,"output_tokens":12,"cache_read_tokens":0}});
        let message: HistoryMessage = serde_json::from_value(new.clone()).unwrap();
        assert_eq!(message.response_stats.as_ref().unwrap().duration_secs, None);
        assert_eq!(message.response_stats.as_ref().unwrap().rayu_credits, None);
        assert_eq!(serde_json::to_value(message).unwrap(), new);

        let with_credits = serde_json::json!({"role":"assistant","content":"answer",
            "response_stats":{"input_tokens":10,"output_tokens":12,"rayu_credits":443.76}});
        let message: HistoryMessage = serde_json::from_value(with_credits.clone()).unwrap();
        assert_eq!(
            message.response_stats.as_ref().unwrap().rayu_credits,
            Some(443.76)
        );
        assert_eq!(serde_json::to_value(message).unwrap(), with_credits);
    }
}
