use crate::tui::app::App;
use crate::tui::{InlineInteractiveState, PickerAction, PickerKind};

pub(super) enum InlinePickerPreviewRequest {
    Model { filter: String },
    SubagentModel { filter: String },
    Login { filter: String },
}

impl InlinePickerPreviewRequest {
    fn kind(&self) -> PickerKind {
        match self {
            Self::Model { .. } | Self::SubagentModel { .. } => PickerKind::Model,
            Self::Login { .. } => PickerKind::Login,
        }
    }

    pub(super) fn filter(&self) -> &str {
        match self {
            Self::Model { filter } | Self::SubagentModel { filter } | Self::Login { filter } => {
                filter
            }
        }
    }

    pub(super) fn open(&self, app: &mut App) {
        match self {
            Self::Model { .. } | Self::SubagentModel { .. } => app.open_model_picker(),
            Self::Login { .. } => app.open_login_picker_inline(),
        }
    }

    pub(super) fn matches_picker(&self, _app: &App, picker: &InlineInteractiveState) -> bool {
        if !picker.preview || picker.kind != self.kind() {
            return false;
        }

        match self {
            Self::Model { .. } => picker
                .entries
                .iter()
                .any(|entry| matches!(entry.action, PickerAction::Model)),
            Self::SubagentModel { .. } => picker.entries.iter().any(|entry| {
                matches!(
                    entry.action,
                    PickerAction::AgentModelChoice {
                        target: crate::tui::AgentModelTarget::Swarm,
                        ..
                    }
                )
            }),
            Self::Login { .. } => true,
        }
    }
}
