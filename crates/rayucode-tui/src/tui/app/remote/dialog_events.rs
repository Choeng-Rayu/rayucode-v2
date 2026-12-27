//! Terminal-event routing for docked bottom dialogs (`permission_dialog`,
//! `question_dialog`, and `model_access_dialog`).

use super::*;

impl App {
    pub(in crate::tui::app) fn has_bottom_panel_dialog(&self) -> bool {
        (self.permission_dialog.is_some() && !self.board_has_the_answers())
            || self.question_dialog.is_some()
            || self.model_access_dialog.is_some()
    }

    pub(in crate::tui::app) fn handle_bottom_dialog_local_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            return false;
        }
        if let Some(dialog) = &mut self.model_access_dialog {
            if let Some(action) = dialog.handle_key(KeyEvent::new(code, modifiers)) {
                self.apply_model_access_dialog_action_local(action);
            }
            return true;
        }
        false
    }
}

pub(super) async fn try_handle_bottom_dialog_event(
    app: &mut App,
    remote: &mut RemoteConnection,
    event: &Option<std::result::Result<Event, std::io::Error>>,
) -> Option<bool> {
    if app.model_access_dialog.is_some() {
        match event {
            Some(Ok(Event::Key(key)))
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('c') => {}
            Some(Ok(Event::Key(key))) => {
                if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                    crate::tui::ui::note_key_event_read();
                    app.note_client_interaction();
                    if !(key.kind == KeyEventKind::Repeat && key.code == KeyCode::Enter)
                        && let Some(dialog) = &mut app.model_access_dialog
                        && let Some(action) = dialog
                            .handle_key(rayucode_tui_core::korean_input::normalize_key_event(*key))
                    {
                        handle_remote_model_access_action(app, remote, action).await;
                    }
                }
                return Some(key.kind != KeyEventKind::Release);
            }
            _ => {}
        }
    }
    None
}
