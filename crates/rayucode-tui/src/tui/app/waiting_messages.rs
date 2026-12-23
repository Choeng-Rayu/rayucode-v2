//! What the user can do with a message that waits while the AI works: send it now,
//! take it back to edit it, or cancel it, with the mouse or with keys.
use std::time::{Duration, Instant};

use anyhow::Result;

use super::{App, DisplayMessage, KeyCode};
use crate::tui::backend::{RemoteConnection, soft_interrupt_client_id};

/// How long after Ctrl+X the second key of the shortcut may come.
const SECOND_KEY_WITHIN: Duration = Duration::from_secs(3);

/// Something that can be clicked in the rows of the waiting messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WaitingAction {
    /// Stop the current work and go on with the waiting messages.
    SendNow,
    /// Put them back into the message box.
    Edit,
    /// Remove the one with this text. A position could be another one by now.
    Cancel(String),
}

#[derive(Default)]
pub(super) struct WaitingMessages {
    /// Needs the connection to the server, which mouse events do not have.
    action: Option<WaitingAction>,
    first_key: Option<Instant>,
    /// The request that asked the server to drop a message it has already.
    cancel_request: Option<u64>,
}

impl App {
    /// Do `action`, now or as soon as the connection is at hand.
    pub(super) fn act_on_waiting(&mut self, action: WaitingAction) {
        if let WaitingAction::Cancel(text) = &action
            && self.cancel_unsent(text)
        {
            self.set_status_notice("Cancelled the message");
        } else if self.is_remote {
            self.waiting.action = Some(action);
        } else {
            match action {
                WaitingAction::SendNow if self.is_processing => self.stop_and_send_local(),
                WaitingAction::SendNow => {}
                WaitingAction::Edit => {
                    self.retrieve_pending_message_for_edit();
                }
                WaitingAction::Cancel(text) => {
                    self.pending_soft_interrupts.retain(|other| *other != text);
                }
            }
        }
    }

    /// [`stop_and_send`] without a server. The interleave slot is cleared when a turn is
    /// cancelled, so what it holds goes to the queue.
    pub(super) fn stop_and_send_local(&mut self) {
        self.cancel_requested = true;
        let mut followups = std::mem::take(&mut self.pending_soft_interrupts);
        self.pending_soft_interrupt_requests.clear();
        if let Some(interleave) = self.interleave_message.take()
            && !interleave.trim().is_empty()
        {
            followups.push(interleave);
            // Queued follow-ups are text-only, so carry staged images
            // back to the composer instead of dropping them silently.
            self.pending_images.append(&mut self.interleave_images);
        }
        self.interleave_images.clear();
        followups.append(&mut self.queued_messages);
        self.queued_messages = followups;
        self.set_status_notice("Interrupting... sending your next prompt");
    }

    /// Remove a message that only this client knows about.
    fn cancel_unsent(&mut self, text: &str) -> bool {
        if let Some(index) = self.queued_messages.iter().position(|other| other == text) {
            let images = |messages: &[String]| -> usize {
                messages.iter().map(|message| image_count(message)).sum()
            };
            // The images of all queued messages are in one list, in the same order.
            let start = images(&self.queued_messages[..index]);
            let end = start + image_count(text);
            let have = self.queued_message_images.len();
            self.queued_message_images
                .drain(start.min(have)..end.min(have));
            self.queued_messages.remove(index);
        } else if let Some(index) = self.queued_commands.iter().position(|other| other == text) {
            self.queued_commands.remove(index);
        } else if self.interleave_message.as_deref() == Some(text) {
            self.interleave_message = None;
            self.interleave_images.clear();
        } else {
            return false;
        }
        if !self.has_queued_followups() {
            self.pending_queued_dispatch = false;
        }
        true
    }

    /// Ctrl+X Ctrl+S sends the waiting messages now, and Ctrl+X Ctrl+X cancels the last
    /// one. True if `code`, pressed with Ctrl, belongs to that. With text in the message
    /// box Ctrl+X still cuts it.
    pub(super) fn handle_waiting_key(&mut self, code: KeyCode) -> bool {
        let first = self.waiting.first_key.take();
        if !self.input.is_empty() || !self.is_processing || !self.has_pending_user_followup() {
            return false;
        }
        let second = first.is_some_and(|at| at.elapsed() < SECOND_KEY_WITHIN);
        match (code, second) {
            (KeyCode::Char('x'), false) => {
                self.waiting.first_key = Some(Instant::now());
                self.set_status_notice("Ctrl+S: send now · Ctrl+X: cancel the last message");
            }
            (KeyCode::Char('x'), true) => {
                let mine = |text: &&String| !super::commands::is_poke_message(text);
                let last = self.queued_messages.iter().rev().find(mine);
                let last = last
                    .or(self.interleave_message.as_ref())
                    .or(self.pending_soft_interrupts.last());
                if let Some(text) = last.cloned() {
                    self.act_on_waiting(WaitingAction::Cancel(text));
                }
            }
            (KeyCode::Char('s'), true) => self.act_on_waiting(WaitingAction::SendNow),
            _ => return false,
        }
        // It explains what these keys do in the message box.
        self.hotkey_feedback = None;
        true
    }

    /// The answer of the server to [`cancel_sent`]. False if it is for something else.
    pub(super) fn finish_waiting_cancel(&mut self, id: u64, too_late: bool) -> bool {
        if self.waiting.cancel_request != Some(id) {
            return false;
        }
        self.waiting.cancel_request = None;
        self.set_status_notice(if too_late {
            "Too late to cancel: the AI already has that message"
        } else {
            "Cancelled the message"
        });
        true
    }
}

/// How many images a message brings along. Each has a marker in the text.
fn image_count(message: &str) -> usize {
    let mut count = 0;
    while message.contains(&format!("[image {}]", count + 1)) {
        count += 1;
    }
    count
}

/// Do what was clicked, or chosen with the keys, since the last call.
pub(super) async fn run_waiting_action(app: &mut App, remote: &mut RemoteConnection) -> Result<()> {
    match app.waiting.action.take() {
        Some(WaitingAction::SendNow) if app.is_processing && app.has_pending_user_followup() => {
            stop_and_send(app, remote).await?;
        }
        Some(WaitingAction::Edit) => {
            edit_waiting(app, remote).await;
        }
        Some(WaitingAction::Cancel(text)) => cancel_sent(app, remote, text).await?,
        Some(WaitingAction::SendNow) | None => {}
    }
    Ok(())
}

/// Stop this turn and run what the user wrote meanwhile. The server leaves an unsent soft
/// interrupt queued on cancel, and the follow-up recovery path sends it as the next turn.
/// Auto-poke stays on: this is a redirect, not "stop everything".
pub(super) async fn stop_and_send(app: &mut App, remote: &mut RemoteConnection) -> Result<()> {
    remote
        .cancel_with_reason("keyboard_escape_redirect")
        .await?;
    app.remote_interrupt_ack_deadline = Some(Instant::now() + Duration::from_secs(3));
    app.set_status_notice("Interrupting... sending your next prompt");
    Ok(())
}

/// Put the waiting messages back into the message box. False if there are none, or if it
/// has other text.
pub(super) async fn edit_waiting(app: &mut App, remote: &mut RemoteConnection) -> bool {
    let sent = !app.pending_soft_interrupts.is_empty();
    let had_pending = app.retrieve_pending_message_for_edit();
    if had_pending
        && sent
        && let Err(error) = remote.cancel_soft_interrupts().await
    {
        app.push_display_message(DisplayMessage::error(format!(
            "Recalled draft retained, but server interrupt cancellation failed: {error}"
        )));
        app.set_status_notice("Draft recalled locally; server cancellation failed");
    }
    had_pending
}

/// Ask the server to drop a message that the AI has not read yet.
async fn cancel_sent(app: &mut App, remote: &mut RemoteConnection, text: String) -> Result<()> {
    let Some(index) = app.pending_soft_interrupts.iter().position(|m| *m == text) else {
        app.set_status_notice("Too late to cancel: the AI already has that message");
        return Ok(());
    };
    let sent = app
        .sent_soft_interrupts
        .iter()
        .position(|(_, m)| *m == text);
    if let Some(sent) = sent {
        let request = app.sent_soft_interrupts[sent].0;
        let ids = vec![soft_interrupt_client_id(request)];
        app.waiting.cancel_request = Some(remote.cancel_soft_interrupts_by_id(ids).await?);
        app.sent_soft_interrupts.remove(sent);
        app.pending_soft_interrupt_requests
            .retain(|(id, _)| *id != request);
        app.pending_soft_interrupts.remove(index);
    } else {
        // Its name is unknown after a reload, so drop all and queue the others here.
        remote.cancel_soft_interrupts().await?;
        app.pending_soft_interrupts.remove(index);
        let mut others = std::mem::take(&mut app.pending_soft_interrupts);
        app.pending_soft_interrupt_requests.clear();
        app.sent_soft_interrupts.clear();
        others.append(&mut app.queued_messages);
        app.queued_messages = others;
        app.set_status_notice("Cancelled the message");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::create_test_app;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn working_app() -> App {
        let mut app = create_test_app();
        app.is_processing = true;
        app.status = crate::tui::app::ProcessingStatus::Streaming;
        app
    }

    fn screen(app: &App, width: u16) -> Vec<String> {
        let backend = ratatui::backend::TestBackend::new(width, 28);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows = buffer.content.chunks(width.into());
        rows.map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    /// Click the first `label` on the row that has `row_text`.
    fn click(app: &mut App, row_text: &str, label: &str) {
        let rows = screen(app, 100);
        let row = rows.iter().position(|row| row.contains(row_text)).unwrap();
        let column = rows[row][..rows[row].find(label).unwrap()].chars().count();
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        });
    }

    #[test]
    fn a_click_cancels_only_that_message_and_its_images() {
        let mut app = working_app();
        app.queued_messages = [
            "first [image 1]",
            "second [image 1] [image 2]",
            "third [image 1]",
        ]
        .map(String::from)
        .to_vec();
        app.queued_message_images = ["a", "b", "c", "d"]
            .map(|image| ("image/png".to_string(), image.to_string()))
            .to_vec();
        click(&mut app, "second", "✕");
        assert_eq!(app.queued_messages, ["first [image 1]", "third [image 1]"]);
        let left: Vec<&str> = app
            .queued_message_images
            .iter()
            .map(|(_, image)| image.as_str())
            .collect();
        assert_eq!(left, ["a", "d"]);
    }

    #[test]
    fn the_row_below_sends_or_edits_all_of_them() {
        let mut app = working_app();
        app.is_remote = true;
        app.queued_messages = vec!["what now".to_string()];
        click(&mut app, "Queued", "Send now");
        assert_eq!(app.waiting.action, Some(WaitingAction::SendNow));
        click(&mut app, "Queued", "Edit");
        assert_eq!(app.waiting.action, Some(WaitingAction::Edit));

        // One that the server has already needs its answer.
        app.queued_messages.clear();
        app.track_pending_soft_interrupt(7, "steer".to_string());
        assert!(screen(&app, 100).concat().contains("at its next step"));
        click(&mut app, "steer", "✕");
        let cancel = WaitingAction::Cancel("steer".to_string());
        assert_eq!(app.waiting.action, Some(cancel));
        app.waiting.cancel_request = Some(9);
        assert!(!app.finish_waiting_cancel(8, false));
        assert!(app.finish_waiting_cancel(9, true));
    }

    #[test]
    fn ctrl_x_starts_the_shortcuts_only_with_an_empty_message_box() {
        let mut app = working_app();
        app.is_remote = true;
        assert!(!app.handle_waiting_key(KeyCode::Char('x')), "nothing waits");
        app.queued_messages = vec!["one".to_string(), "two".to_string()];
        assert!(!app.handle_waiting_key(KeyCode::Char('s')), "Ctrl+S alone");
        app.input = "text".to_string();
        assert!(!app.handle_waiting_key(KeyCode::Char('x')), "cuts the text");
        app.input.clear();
        for key in ['x', 'x'] {
            assert!(app.handle_waiting_key(KeyCode::Char(key)));
        }
        assert_eq!(app.queued_messages, ["one"]);
        for key in ['x', 's'] {
            assert!(app.handle_waiting_key(KeyCode::Char(key)));
        }
        assert_eq!(app.waiting.action, Some(WaitingAction::SendNow));
    }

    #[test]
    fn a_long_message_never_hides_the_buttons() {
        let mut app = working_app();
        app.queued_messages = vec!["ខ្ញុំរៀនភាសាខ្មែរ long text\n".repeat(20)];
        for width in [30, 60, 100] {
            let rows = screen(&app, width);
            assert!(
                rows.iter().any(|row| row.contains('✕')),
                "{width}: {rows:#?}"
            );
            assert!(
                rows.iter().any(|row| row.contains("Send now")),
                "{width}: {rows:#?}"
            );
        }
        app.is_processing = false;
        assert!(!screen(&app, 100).concat().contains("Send now"));
    }
}
