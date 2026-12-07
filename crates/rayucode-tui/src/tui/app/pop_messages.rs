use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::KeyCode;

use crate::rayu::{
    RayuPopMessage, fetch_active_pop_messages, filter_unseen_pop_messages,
    mark_pop_message_id_seen, read_seen_pop_message_ids,
};

use super::{App, commands_dispatch, helpers};

const POLL_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone)]
pub struct PopMessageCalloutView<'a> {
    pub message: &'a RayuPopMessage,
    pub total_unseen: usize,
}

#[derive(Debug, Clone)]
pub struct PopMessagesOverlayView<'a> {
    pub messages: &'a [RayuPopMessage],
    pub selected: usize,
    pub scroll: usize,
    pub max_scroll_sink: &'a std::cell::Cell<usize>,
    pub refreshing: bool,
    pub notice: Option<&'a str>,
}

#[derive(Debug)]
struct PopMessagesOverlayState {
    selected: usize,
    scroll: usize,
    max_scroll: std::cell::Cell<usize>,
    notice: Option<String>,
}

impl Default for PopMessagesOverlayState {
    fn default() -> Self {
        Self {
            selected: 0,
            scroll: 0,
            max_scroll: std::cell::Cell::new(usize::MAX),
            notice: None,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct PopMessagesState {
    active: Vec<RayuPopMessage>,
    unseen: Vec<RayuPopMessage>,
    overlay: Option<PopMessagesOverlayState>,
    fetch_rx: Option<mpsc::Receiver<Option<Vec<RayuPopMessage>>>>,
    last_fetch_started: Option<Instant>,
    initial_fetch_started: bool,
}

impl PopMessagesState {
    pub(super) fn callout_view(&self) -> Option<PopMessageCalloutView<'_>> {
        let message = self.unseen.first()?;
        Some(PopMessageCalloutView {
            message,
            total_unseen: self.unseen.len(),
        })
    }

    pub(super) fn overlay_view(&self) -> Option<PopMessagesOverlayView<'_>> {
        let overlay = self.overlay.as_ref()?;
        Some(PopMessagesOverlayView {
            messages: &self.active,
            selected: overlay
                .selected
                .min(self.active.len().saturating_sub(1)),
            scroll: overlay.scroll,
            max_scroll_sink: &overlay.max_scroll,
            refreshing: self.fetch_rx.is_some(),
            notice: overlay.notice.as_deref(),
        })
    }

    pub(super) fn is_overlay_open(&self) -> bool {
        self.overlay.is_some()
    }

    pub(super) fn close_overlay(&mut self) {
        self.overlay = None;
    }

    fn apply_fetched(&mut self, fetched: Vec<RayuPopMessage>) -> bool {
        let seen_ids = read_seen_pop_message_ids();
        let next_unseen = filter_unseen_pop_messages(&fetched, &seen_ids);
        let changed = self.active != fetched || self.unseen != next_unseen;
        self.active = fetched;
        self.unseen = next_unseen;
        if let Some(overlay) = &mut self.overlay {
            if self.active.is_empty() {
                overlay.selected = 0;
                overlay.scroll = 0;
            } else if overlay.selected >= self.active.len() {
                overlay.selected = self.active.len() - 1;
            }
        }
        changed
    }

    #[cfg(test)]
    pub(super) fn set_for_tests(
        &mut self,
        active: Vec<RayuPopMessage>,
        unseen: Vec<RayuPopMessage>,
    ) {
        self.active = active;
        self.unseen = unseen;
    }
}

fn pop_messages_auto_fetch_disabled() -> bool {
    if cfg!(test) {
        return true;
    }
    std::env::var("RAYU_DISABLE_POP_MESSAGES")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

impl App {
    /// Poll background pop-message fetches and kick off initial / periodic fetches.
    pub(super) fn poll_pop_messages(&mut self) -> bool {
        if self.is_replay {
            return false;
        }
        let mut changed = false;

        if let Some(rx) = &self.pop_messages.fetch_rx {
            match rx.try_recv() {
                Ok(Some(fetched)) => {
                    self.pop_messages.fetch_rx = None;
                    changed |= self.pop_messages.apply_fetched(fetched);
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.pop_messages.fetch_rx = None;
                    if self.pop_messages.overlay.is_some() {
                        changed = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if pop_messages_auto_fetch_disabled() || self.pop_messages.fetch_rx.is_some() {
            return changed;
        }

        let should_fetch = if !self.pop_messages.initial_fetch_started {
            true
        } else {
            self.pop_messages
                .last_fetch_started
                .is_some_and(|t| t.elapsed() >= POLL_INTERVAL)
        };
        if should_fetch {
            self.trigger_pop_messages_refresh();
        }

        changed
    }

    /// Trigger an asynchronous refresh of active CLI announcements.
    pub(super) fn trigger_pop_messages_refresh(&mut self) {
        if self.is_replay || self.pop_messages.fetch_rx.is_some() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.pop_messages.fetch_rx = Some(rx);
        self.pop_messages.initial_fetch_started = true;
        self.pop_messages.last_fetch_started = Some(Instant::now());
        handle.spawn(async move {
            let fetched = fetch_active_pop_messages("cli").await;
            let _ = tx.send(fetched);
        });
    }

    /// Force-refresh active announcements after Rayu login/logout so
    /// authenticated/plan-targeted announcements appear or clear immediately.
    /// Replaces any in-flight fetch receiver so a stale pre-auth response
    /// cannot overwrite the post-auth result.
    pub(super) fn refresh_pop_messages_on_auth_change(&mut self) {
        if self.is_replay || pop_messages_auto_fetch_disabled() {
            return;
        }
        self.pop_messages.fetch_rx = None;
        self.trigger_pop_messages_refresh();
    }

    /// Returns whether the inline announcement callout is currently eligible to
    /// be displayed above the composer (matching `ui.rs` gating).
    pub(super) fn can_display_pop_message_callout(&self) -> bool {
        !self.is_replay
            && !self.pop_messages.is_overlay_open()
            && self.permission_dialog.is_none()
            && self.question_dialog.is_none()
            && self.model_access_dialog.is_none()
            && self.pending_login.is_none()
            && self.inline_interactive_state.is_none()
            && self.inline_view_state.is_none()
            && !self.terminal_clear_collapsed()
    }

    /// Dismiss the currently displayed inline announcement and persist its ID
    /// in `~/.rayu/pop-messages-seen-cli.json`.
    pub(super) fn dismiss_active_pop_message(&mut self) -> bool {
        if self.pop_messages.unseen.is_empty() || !self.can_display_pop_message_callout() {
            return false;
        }
        let dismissed = self.pop_messages.unseen.remove(0);
        if !cfg!(test) {
            let _ = mark_pop_message_id_seen(dismissed.id);
        }
        true
    }

    /// Scroll the `/notifications` overlay by one line in `direction` (`< 0` up, `> 0` down).
    pub(super) fn scroll_pop_messages_overlay_by(&mut self, direction: i16) -> bool {
        let Some(overlay) = &mut self.pop_messages.overlay else {
            return false;
        };
        let max_scroll = overlay.max_scroll.get();
        let clamped = overlay.scroll.min(max_scroll);
        overlay.scroll = if direction < 0 {
            clamped.saturating_sub(1)
        } else {
            clamped.saturating_add(1).min(max_scroll)
        };
        true
    }

    /// Open the `/notifications` overlay showing all currently active announcements.
    pub(super) fn open_pop_messages_overlay(&mut self) {
        self.pop_messages.overlay = Some(PopMessagesOverlayState::default());
        if !pop_messages_auto_fetch_disabled() {
            self.trigger_pop_messages_refresh();
        }
        self.set_status_notice("Notifications");
    }

    /// Handle keyboard navigation inside the `/notifications` overlay.
    pub(super) fn handle_pop_messages_overlay_key(&mut self, code: KeyCode) {
        let Some(overlay) = &mut self.pop_messages.overlay else {
            return;
        };
        let count = self.pop_messages.active.len();
        let max_scroll = overlay.max_scroll.get();
        let clamped_scroll = overlay.scroll.min(max_scroll);
        match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.pop_messages.overlay = None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                overlay.scroll = clamped_scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                overlay.scroll = clamped_scroll.saturating_add(1).min(max_scroll);
            }
            KeyCode::PageUp => {
                overlay.scroll = clamped_scroll.saturating_sub(10);
            }
            KeyCode::PageDown => {
                overlay.scroll = clamped_scroll.saturating_add(10).min(max_scroll);
            }
            KeyCode::Right | KeyCode::Char('n') if count > 1 => {
                overlay.selected = (overlay.selected + 1) % count;
                overlay.scroll = 0;
                overlay.max_scroll.set(usize::MAX);
                overlay.notice = None;
            }
            KeyCode::Left | KeyCode::Char('p') if count > 1 => {
                overlay.selected = if overlay.selected == 0 {
                    count - 1
                } else {
                    overlay.selected - 1
                };
                overlay.scroll = 0;
                overlay.max_scroll.set(usize::MAX);
                overlay.notice = None;
            }
            KeyCode::Char('r') => {
                overlay.notice = Some("Refreshing announcements...".to_string());
                self.trigger_pop_messages_refresh();
            }
            KeyCode::Char('o') | KeyCode::Enter => {
                let selected_idx = overlay.selected.min(count.saturating_sub(1));
                let cta_url = self
                    .pop_messages
                    .active
                    .get(selected_idx)
                    .and_then(|m| m.cta_url.clone());
                if let Some(url) = cta_url {
                    self.open_pop_message_cta_url(&url);
                }
            }
            _ => {}
        }
    }

    fn open_pop_message_cta_url(&mut self, url: &str) {
        let trimmed = url.trim();
        let allowed = url::Url::parse(trimmed).ok().is_some_and(|parsed| {
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return false;
            }
            match parsed.scheme() {
                "https" => parsed.host_str().is_some(),
                "http" => parsed.host_str().is_some_and(|h| {
                    let host = h.trim_start_matches('[').trim_end_matches(']');
                    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
                }),
                _ => false,
            }
        });
        if !allowed {
            if let Some(overlay) = &mut self.pop_messages.overlay {
                overlay.notice = Some("Refused to open unsafe URL.".to_string());
            }
            return;
        }
        if commands_dispatch::ssh_local_action_blocked(self, "Opening a browser URL") {
            if let Some(overlay) = &mut self.pop_messages.overlay {
                overlay.notice = Some(format!("Copy and open in your browser: {trimmed}"));
            }
            return;
        }
        match helpers::open_path_or_url_detached(trimmed) {
            Ok(()) => {
                if let Some(overlay) = &mut self.pop_messages.overlay {
                    overlay.notice = Some(format!("Opened in browser: {trimmed}"));
                }
                self.set_status_notice("Opened announcement link in browser");
            }
            Err(err) => {
                if let Some(overlay) = &mut self.pop_messages.overlay {
                    overlay.notice = Some(format!("Open manually ({err}): {trimmed}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::create_test_app;

    fn sample_msg(id: u64, title: &str, body: &str, tone: &str) -> RayuPopMessage {
        RayuPopMessage {
            id,
            title: Some(title.to_string()),
            body: body.to_string(),
            tone: tone.to_string(),
            cta_label: None,
            cta_url: None,
            image_url: None,
            updated_at: None,
        }
    }

    fn render_buffer(app: &App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn inline_pop_message_callout_renders_vertical_bar_and_esc_hint() {
        let mut app = create_test_app();
        let msg = sample_msg(
            1,
            "Auto is now the default agent mode",
            "Press Shift+Tab to switch agent modes, or change Agent Mode in /config.",
            "info",
        );
        app.pop_messages
            .set_for_tests(vec![msg.clone()], vec![msg]);

        for width in [55u16, 80, 120] {
            let rendered = render_buffer(&app, width, 24);
            assert!(
                rendered.contains("┃ Auto is now the default agent mode"),
                "expected vertical-bar callout title at width {width}:\n{rendered}"
            );
            assert!(
                rendered.contains("┃ esc to dismiss"),
                "expected esc to dismiss hint at width {width}:\n{rendered}"
            );
        }
    }

    #[test]
    fn esc_dismisses_inline_callout_when_idle_and_advances_queue() {
        let mut app = create_test_app();
        let first = sample_msg(10, "First notice", "Body one", "info");
        let second = sample_msg(11, "Second notice", "Body two", "warning");
        app.pop_messages.set_for_tests(
            vec![first.clone(), second.clone()],
            vec![first, second],
        );

        assert!(app.dismiss_active_pop_message());
        let callout = app.pop_messages.callout_view().unwrap();
        assert_eq!(callout.message.id, 11);
        assert_eq!(callout.total_unseen, 1);

        assert!(app.dismiss_active_pop_message());
        assert!(app.pop_messages.callout_view().is_none());
        assert!(!app.dismiss_active_pop_message());
    }

    #[test]
    fn notifications_overlay_renders_active_messages_and_navigates() {
        let mut app = create_test_app();
        let first = sample_msg(21, "Release Notes", "New **features** shipped.", "info");
        let second = sample_msg(22, "Maintenance", "Window at 02:00 UTC.", "warning");
        app.pop_messages
            .set_for_tests(vec![first, second], Vec::new());

        assert!(super::super::state_ui::handle_info_command(
            &mut app,
            "/notifications"
        ));
        assert!(app.pop_messages.is_overlay_open());

        let page1 = render_buffer(&app, 90, 20);
        assert!(
            page1.contains("Announcements (1/2)") && page1.contains("Release Notes"),
            "expected first announcement in overlay:\n{page1}"
        );

        app.handle_pop_messages_overlay_key(KeyCode::Char('n'));
        let page2 = render_buffer(&app, 90, 20);
        assert!(
            page2.contains("Announcements (2/2)") && page2.contains("Maintenance"),
            "expected second announcement after 'n':\n{page2}"
        );

        app.handle_pop_messages_overlay_key(KeyCode::Esc);
        assert!(!app.pop_messages.is_overlay_open());
    }

    #[test]
    fn inline_callout_truncates_with_ellipsis_and_normalizes_bullets() {
        let mut app = create_test_app();
        let msg = sample_msg(
            31,
            "Release highlights",
            "* **First** bullet\n- Second bullet\nLine three\nLine four\nLine five should truncate",
            "info",
        );
        app.pop_messages
            .set_for_tests(vec![msg.clone()], vec![msg]);

        let rendered = render_buffer(&app, 80, 24);
        assert!(
            rendered.contains("┃ • First bullet"),
            "expected star bullet normalized to •:\n{rendered}"
        );
        assert!(
            rendered.contains("┃ • Second bullet"),
            "expected dash bullet normalized to •:\n{rendered}"
        );
        assert!(
            rendered.contains("┃ Line four…"),
            "expected trailing ellipsis on truncated 4th body line:\n{rendered}"
        );
        assert!(
            rendered.contains("/notifications for all"),
            "expected /notifications hint when truncated:\n{rendered}"
        );
    }

    #[test]
    fn dismiss_does_not_fire_when_callout_is_hidden() {
        let mut app = create_test_app();
        let msg = sample_msg(41, "Hidden test", "Should not dismiss while replay", "info");
        app.pop_messages
            .set_for_tests(vec![msg.clone()], vec![msg]);

        app.is_replay = true;
        assert!(!app.dismiss_active_pop_message());
        assert_eq!(app.pop_messages.callout_view().unwrap().message.id, 41);

        app.is_replay = false;
        assert!(app.dismiss_active_pop_message());
        assert!(app.pop_messages.callout_view().is_none());
    }

    #[test]
    fn overlay_mouse_scroll_helper_updates_scroll_offset() {
        let mut app = create_test_app();
        let msg = sample_msg(51, "Scroll test", "Line 1\nLine 2\nLine 3", "info");
        app.pop_messages.set_for_tests(vec![msg], Vec::new());

        assert!(!app.scroll_pop_messages_overlay_by(1));
        app.open_pop_messages_overlay();
        assert!(app.scroll_pop_messages_overlay_by(1));
        assert!(app.scroll_pop_messages_overlay_by(1));
        assert_eq!(app.pop_messages.overlay_view().unwrap().scroll, 2);
        assert!(app.scroll_pop_messages_overlay_by(-1));
        assert_eq!(app.pop_messages.overlay_view().unwrap().scroll, 1);

        // Once rendered on a viewport taller than the short message, max_scroll
        // becomes 0 and subsequent downward scrolls clamp instead of overshooting.
        let _ = render_buffer(&app, 80, 20);
        assert!(app.scroll_pop_messages_overlay_by(1));
        assert_eq!(app.pop_messages.overlay_view().unwrap().scroll, 0);
    }
}
