use super::helpers::slash_command_preview_filter;
use super::preview_request::InlinePickerPreviewRequest;
use super::*;
use crate::tui::PickerKind;
use crossterm::event::{KeyCode, KeyModifiers};

impl App {
    pub(crate) fn model_picker_preview_filter(input: &str) -> Option<String> {
        slash_command_preview_filter(input, &["/model", "/models"])
    }

    pub(crate) fn subagent_model_picker_preview_filter(input: &str) -> Option<String> {
        let filter = slash_command_preview_filter(input, &["/subagent-model"])?;
        let first_word = filter.split_whitespace().next().unwrap_or_default();
        if matches!(
            first_word.to_ascii_lowercase().as_str(),
            "show"
                | "status"
                | "global"
                | "default"
                | "reset"
                | "clear"
                | "none"
                | "inherit"
                | "coordinator"
        ) {
            return None;
        }
        Some(filter)
    }

    pub(crate) fn login_picker_preview_filter(input: &str) -> Option<String> {
        if !crate::rayu::other_providers_enabled() {
            return None;
        }
        slash_command_preview_filter(input, &["/login"])
    }

    fn inline_picker_preview_request(&self, input: &str) -> Option<InlinePickerPreviewRequest> {
        if crate::tui::is_ssh_remote() {
            return Self::model_picker_preview_filter(input)
                .map(|filter| InlinePickerPreviewRequest::Model { filter });
        }
        Self::model_picker_preview_filter(input)
            .map(|filter| InlinePickerPreviewRequest::Model { filter })
            .or_else(|| {
                Self::subagent_model_picker_preview_filter(input)
                    .map(|filter| InlinePickerPreviewRequest::SubagentModel { filter })
            })
            .or_else(|| {
                Self::login_picker_preview_filter(input)
                    .map(|filter| InlinePickerPreviewRequest::Login { filter })
            })
    }

    pub(crate) fn sync_model_picker_preview_from_input(&mut self) {
        self.sync_input_image_attachments();
        let Some(request) = self.inline_picker_preview_request(&self.input) else {
            if self
                .inline_interactive_state
                .as_ref()
                .map(|picker| picker.preview)
                .unwrap_or(false)
            {
                self.inline_interactive_state = None;
            }
            return;
        };

        let should_open = self
            .inline_interactive_state
            .as_ref()
            .map(|picker| !request.matches_picker(self, picker))
            .unwrap_or(true);

        if should_open {
            let saved_input = self.input.clone();
            let saved_cursor = self.cursor_pos;
            let append_model_filter_space = matches!(
                request,
                InlinePickerPreviewRequest::Model { ref filter }
                | InlinePickerPreviewRequest::SubagentModel { ref filter }
                    if filter.is_empty()
            ) && matches!(
                saved_input.trim_start(),
                "/model" | "/models" | "/subagent-model"
            ) && saved_cursor == saved_input.len();
            if matches!(request, InlinePickerPreviewRequest::SubagentModel { .. }) {
                self.agent_models_global_scope = false;
            }
            request.open(self);
            let mut preview_opened = false;
            if let Some(ref mut picker) = self.inline_interactive_state {
                picker.preview = true;
                preview_opened = true;
            }
            // Preview must not steal the user's command input.
            self.input = saved_input;
            self.cursor_pos = saved_cursor;
            // Once the model picker is visible, put the cursor in its filter
            // argument so typing narrows models instead of extending `/model`.
            if preview_opened && append_model_filter_space {
                self.input.push(' ');
                self.cursor_pos = self.input.len();
            }
        }

        if let Some(mut picker) = self.inline_interactive_state.take() {
            if picker.preview {
                if matches!(request, InlinePickerPreviewRequest::SubagentModel { .. }) {
                    self.configure_agent_model_picker(
                        &mut picker,
                        crate::tui::AgentModelTarget::Swarm,
                    );
                }
                picker.filter = request.filter().to_string();
                Self::apply_inline_interactive_filter(&mut picker);
            }
            self.inline_interactive_state = Some(picker);
        }
    }

    pub(crate) fn activate_picker_from_preview(&mut self) -> bool {
        if !self
            .inline_interactive_state
            .as_ref()
            .map(|picker| picker.preview)
            .unwrap_or(false)
        {
            return false;
        }

        if self
            .inline_interactive_state
            .as_ref()
            .is_some_and(|picker| picker.kind == PickerKind::Login)
        {
            let filter_trimmed = self
                .inline_interactive_state
                .as_ref()
                .map(|picker| picker.filter.trim().to_string())
                .unwrap_or_default();
            if crate::rayu::is_rayu_api_key_alias(&filter_trimmed) {
                self.inline_interactive_state = None;
                self.input.clear();
                self.cursor_pos = 0;
                self.start_rayu_api_key_login();
                return true;
            }
            if !filter_trimmed.is_empty()
                && self
                    .inline_interactive_state
                    .as_ref()
                    .is_some_and(|picker| picker.filtered.is_empty())
            {
                // Let normal `/login <arg>` dispatch handle exact aliases or
                // report the unknown provider instead of silently dropping it.
                self.inline_interactive_state = None;
                return false;
            }
        }

        if let Some(ref mut picker) = self.inline_interactive_state {
            picker.preview = false;
        }
        if self
            .inline_interactive_state
            .as_ref()
            .map(|picker| picker.kind == PickerKind::Usage)
            .unwrap_or(false)
        {
            if let Some(ref mut picker) = self.inline_interactive_state {
                picker.column = 0;
            }
            self.input.clear();
            self.cursor_pos = 0;
            return true;
        }
        // `/login` + immediate Enter must not silently start the first
        // provider's login flow. With no filter and no explicit selection,
        // just focus the picker so the user chooses deliberately.
        if self
            .inline_interactive_state
            .as_ref()
            .map(|picker| {
                picker.kind == PickerKind::Login && picker.filter.is_empty() && picker.selected == 0
            })
            .unwrap_or(false)
        {
            if let Some(ref mut picker) = self.inline_interactive_state {
                picker.column = 0;
            }
            self.input.clear();
            self.cursor_pos = 0;
            return true;
        }
        self.input.clear();
        self.cursor_pos = 0;
        let _ = self.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE);
        true
    }
}
