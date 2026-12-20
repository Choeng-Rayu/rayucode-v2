use super::{CommDeliveryMode, PlanItem};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
pub(super) struct CommunicateInput {
    pub(super) action: String,
    #[serde(default)]
    pub(super) key: Option<String>,
    #[serde(default)]
    pub(super) value: Option<String>,
    #[serde(default)]
    pub(super) message: Option<String>,
    #[serde(default)]
    pub(super) to_session: Option<String>,
    /// Cross-swarm DM target: swarm label or id (see list_swarms).
    #[serde(default)]
    pub(super) to_swarm: Option<String>,
    #[serde(default)]
    pub(super) channel: Option<String>,
    #[serde(default)]
    pub(super) proposer_session: Option<String>,
    #[serde(default)]
    pub(super) reason: Option<String>,
    #[serde(default)]
    pub(super) target_session: Option<String>,
    #[serde(default)]
    pub(super) role: Option<String>,
    #[serde(default)]
    pub(super) working_dir: Option<String>,
    #[serde(default)]
    pub(super) initial_message: Option<String>,
    #[serde(default)]
    pub(super) prompt: Option<String>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
    #[serde(default)]
    pub(super) task_id: Option<String>,
    #[serde(default)]
    pub(super) spawn_if_needed: Option<bool>,
    #[serde(default)]
    pub(super) prefer_spawn: Option<bool>,
    #[serde(default)]
    pub(super) plan_items: Option<Vec<PlanItem>>,
    #[serde(default)]
    pub(super) target_status: Option<Vec<String>>,
    #[serde(default)]
    pub(super) session_ids: Option<Vec<String>>,
    #[serde(default)]
    pub(super) mode: Option<String>,
    #[serde(default)]
    pub(super) timeout_minutes: Option<u64>,
    #[serde(default)]
    pub(super) wake: Option<bool>,
    #[serde(default)]
    pub(super) background: Option<bool>,
    #[serde(default)]
    pub(super) notify: Option<bool>,
    #[serde(default)]
    pub(super) delivery: Option<CommDeliveryMode>,
    #[serde(default)]
    pub(super) force: Option<bool>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) validation: Option<String>,
    #[serde(default)]
    pub(super) follow_up: Option<String>,
    #[serde(default)]
    pub(super) spawn_mode: Option<String>,
    /// One-line summary shown collapsed in the recipient's UI for long
    /// message/report bodies. Required when the body exceeds the collapse
    /// threshold.
    #[serde(default)]
    pub(super) tldr: Option<String>,
    /// Optional model override. Under a strict allowlist only exact entries
    /// pass. Otherwise the coordinator may choose (`swarm_model_autoselect`).
    #[serde(default)]
    pub(super) model: Option<String>,
    /// User agent profile name. Resolves to the profile's model and effort.
    #[serde(default)]
    pub(super) profile: Option<String>,
    /// Short human-readable label for a spawned agent shown in swarm UI.
    /// Required and nonblank for the explicit `spawn` action.
    #[serde(default)]
    pub(super) label: Option<String>,
    /// Phase (todo `stage`) a spawned worker's lane joins. Defaults to the
    /// active phase.
    #[serde(default, alias = "stage")]
    pub(super) phase: Option<u32>,
    /// Explicitly reassign a lane already owned by another live worker.
    #[serde(default)]
    pub(super) reassign: Option<bool>,
    /// Internal-only worker permission mode pin (honored only under
    /// `ToolExecutionMode::Direct`, e.g. `/review` and `/judge` read-only workers).
    #[serde(default)]
    pub(super) permission_mode: Option<crate::protocol::PermissionMode>,
}

impl CommunicateInput {
    /// The model field forwarded to the server: a profile wins and travels as
    /// `profile:<name>` so the server resolves it with session profiles.
    pub(super) fn spawn_model(&self) -> Option<String> {
        self.profile
            .as_deref()
            .map(str::trim)
            .filter(|profile| !profile.is_empty())
            .map(|profile| {
                format!(
                    "profile:{}",
                    profile.strip_prefix("profile:").unwrap_or(profile).trim()
                )
            })
            .or_else(|| self.model.clone())
    }

    pub(super) fn spawn_initial_message(&self) -> Option<String> {
        self.initial_message
            .as_ref()
            .filter(|message| !message.trim().is_empty())
            .cloned()
            .or_else(|| {
                self.prompt
                    .as_ref()
                    .filter(|prompt| !prompt.trim().is_empty())
                    .cloned()
            })
    }

    pub(super) fn required_spawn_label(&self) -> anyhow::Result<String> {
        let label = self
            .label
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("'label' is required for spawn action"))?
            .trim();
        if label.is_empty() {
            return Err(anyhow::anyhow!(
                "'label' must not be blank for spawn action"
            ));
        }
        Ok(label.to_string())
    }
}
