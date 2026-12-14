//! Remote terminal-event routing for docked bottom dialogs (`model_access_dialog`
//! and `rayu_auth_panel`).

use super::*;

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

    match app.handle_rayu_auth_panel_remote_event(event) {
        super::super::rayu_auth_panel::RemoteRayuPanelEvent::NotActive
        | super::super::rayu_auth_panel::RemoteRayuPanelEvent::PassThrough => None,
        super::super::rayu_auth_panel::RemoteRayuPanelEvent::ScrollHistory(delta) => {
            if delta < 0 {
                app.scroll_up((-delta) as usize);
            } else {
                app.scroll_down(delta as usize);
            }
            dispatch_compacted_history_load(app, remote).await;
            Some(true)
        }
        super::super::rayu_auth_panel::RemoteRayuPanelEvent::Consumed { needs_redraw } => {
            Some(needs_redraw)
        }
    }
}
