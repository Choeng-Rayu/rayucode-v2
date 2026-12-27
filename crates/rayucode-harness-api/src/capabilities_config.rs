use serde::{Deserialize, Serialize};

pub const CAPABILITIES_CAPABILITY: &str = "capabilities_v1";
pub const CONFIG_CAPABILITY: &str = "config_v1";
pub const FRAME_FIDELITY_CAPABILITY: &str = "frame_fidelity_v1";
/// The bridge honors `--product`/`RAYU_PRODUCT`: its daemon uses that
/// product's own Rayu sign-in and runtime sockets while sharing `~/.rayu`
/// (sessions, skills, MCP, configuration) with every other product, and it
/// refuses to resume a session that is live in another product's daemon.
/// Advertised together with [`product_capability`] naming the product.
pub const PRODUCT_ISOLATION_CAPABILITY: &str = "product_isolation";
/// Prefix of the capability naming the product a bridge serves.
pub const PRODUCT_CAPABILITY_PREFIX: &str = "product:";
/// Bridge surfaces per-model access/policy governance metadata on `ModelRouteInfo`
/// and structured `detail_code`/`model_code`/`request_url` fields on `ApiEvent::Error`.
pub const MODEL_ACCESS_GOVERNANCE_CAPABILITY: &str = "model_access_governance";
/// Daemon keeps unattached control connections alive across lightweight control requests
/// (eliminating disposable socket churn for `global_runtime_command`, auth notifications, etc.).
pub const PERSISTENT_CONTROL_STREAM_CAPABILITY: &str = "persistent_control_stream";
/// Daemon and bridge support tail-first / paged `get_history` (`limit`, `before_index`)
/// returning `has_more`, `next_before_index`, and `total_messages`.
pub const HISTORY_PAGINATION_CAPABILITY: &str = "history_pagination";
/// One shared daemon and API bridge serve CLI, Desktop, and VS Code while
/// resolving Rayu sign-in, refresh, and billing per connection `product`.
pub const SHARED_DAEMON_CAPABILITY: &str = "shared_daemon_v1";
/// Multiple UIs can attach to the same live session simultaneously, mirroring
/// prompts (`peer_user_message`) and surfacing `SessionInfo.active_products`.
pub const MULTI_PRODUCT_SESSIONS_CAPABILITY: &str = "multi_product_sessions";
/// Local API bridge supports idle-only safe `upgrade_runtime` against verified
/// binaries inside the shared builds store.
pub const UPGRADE_RUNTIME_CAPABILITY: &str = "upgrade_runtime_v1";
/// Daemon uses the unified single subagent default resolver (`decision`,
/// `source`, `fallback_reason`, `legacy_conflict` in `agents`/`subagent_model`
/// runtime command outputs), enforces server-side coordinator override policy,
/// and exposes the `/agent` command alias.
pub const SUBAGENT_DEFAULT_CAPABILITY: &str = "subagent_default_v1";
/// Daemon supports explicit deterministic `/init` (`RuntimeCommand::Init`) with
/// `--deep`, `--refresh`, `--force`, `--dry-run`, and `--status`.
pub const PROJECT_INIT_CAPABILITY: &str = "project_init_v1";
/// Every compaction that starts also reports how it ended
/// (`ApiEvent::CompactionEnded`), so a client can show it as pending until then.
pub const COMPACTION_OUTCOME_CAPABILITY: &str = "compaction_outcome_v1";
/// `context usage` tells what fills the context, also while the AI is working.
/// `autocompact` reads and sets the size at which chats on a model are compacted
/// by themselves. `ApiRequest::Compact` takes `instructions`.
pub const CONTEXT_USAGE_CAPABILITY: &str = "context_usage_v1";
/// `phone` pairs the RayuCode phone app with this computer and answers with a
/// [`crate::PhoneStatus`]. Works without a session.
pub const PHONE_CAPABILITY: &str = "phone_v1";

/// Capability string naming `product` (`cli`, `vscode` or `desktop`).
pub fn product_capability(product: &str) -> String {
    format!("{PRODUCT_CAPABILITY_PREFIX}{product}")
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommandCategory {
    Session,
    Model,
    Quality,
    Tools,
    Runtime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommandDispatch {
    ApiRequest { req: String },
    RuntimeCommand { command: String },
    Skill { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandDescriptor {
    pub name: String,
    pub description: String,
    pub category: CommandCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arg_hint: Option<String>,
    #[serde(default)]
    pub requires_session: bool,
    pub dispatch: CommandDispatch,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PermissionModeDescriptor {
    pub id: String,
    pub label: String,
    pub description: String,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureFlagDescriptor {
    pub key: String,
    pub enabled: bool,
    pub description: String,
    #[serde(default)]
    pub requires_restart: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFieldKind {
    Boolean,
    String,
    Integer,
    Number,
    Enum,
    StringArray,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigApplyMode {
    Immediate,
    NextTurn,
    RestartRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigEnumOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConfigFieldSchema {
    pub key: String,
    pub section: String,
    pub label: String,
    pub description: String,
    pub kind: ConfigFieldKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ConfigEnumOption>>,
    pub default_value: serde_json::Value,
    pub apply_mode: ConfigApplyMode,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageOrigin {
    UserTyped,
    EngineInternal,
    LegacyUnknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageVisibility {
    Visible,
    Hidden,
}
