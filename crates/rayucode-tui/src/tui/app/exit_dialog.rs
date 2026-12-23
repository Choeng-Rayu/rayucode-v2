//! What to do with background tasks, such as a dev server, when the user quits.
//!
//! The server runs them, so they go on after this window is closed. Without a server they
//! end with Rayu.
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use super::{App, KeyCode, KeyModifiers};
use crate::tui::backend::RemoteConnection;
use crate::tui::{BackgroundTaskRowStatus, ExitDialogView};

/// Tasks get some seconds to end by themselves before the server kills them.
const STOP_WITHIN: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExitChoice {
    KeepRunning,
    Stop,
    Stay,
}

impl ExitChoice {
    /// The first one is selected, so Enter never stops a task that could go on.
    fn all(is_remote: bool) -> &'static [Self] {
        if is_remote {
            &[Self::KeepRunning, Self::Stop, Self::Stay]
        } else {
            &[Self::Stop, Self::Stay]
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::KeepRunning => "Exit and keep tasks running",
            Self::Stop => "Exit and stop tasks",
            Self::Stay => "Stay",
        }
    }
}

#[derive(Default)]
pub(super) struct ExitDialog {
    /// The selected choice, while the dialog is open.
    selected: Option<usize>,
    /// Tasks to stop as soon as the connection is at hand.
    to_stop: Vec<String>,
    /// Requests to stop a task that the server has not answered, and since when.
    stopping: Option<(Vec<u64>, Instant)>,
}

impl App {
    /// Ask before quitting. False if no task is running, so that there is nothing to ask.
    pub(super) fn open_exit_dialog(&mut self) -> bool {
        if self.running_tasks().next().is_none() {
            return false;
        }
        self.exit_dialog.selected = Some(0);
        true
    }

    /// Names and ids of the running tasks.
    fn running_tasks(&self) -> impl Iterator<Item = (&str, &str)> {
        self.background_task_rows
            .iter()
            .filter(|row| row.status == BackgroundTaskRowStatus::Running)
            .map(|row| (row.label.as_str(), row.task_id.as_str()))
    }

    pub(super) fn exit_dialog_view(&self) -> Option<ExitDialogView<'_>> {
        let selected = self.exit_dialog.selected?;
        let choices = ExitChoice::all(self.is_remote).iter();
        Some(ExitDialogView {
            selected,
            tasks: self.running_tasks().map(|(name, _)| name).collect(),
            choices: choices.map(|choice| choice.label()).collect(),
        })
    }

    /// Every key belongs to the dialog while it is open.
    pub(super) fn handle_exit_dialog_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        let Some(selected) = self.exit_dialog.selected else {
            return false;
        };
        let choices = ExitChoice::all(self.is_remote);
        match code {
            // Pressed twice it quits at once, as without the dialog.
            KeyCode::Char('c' | 'd') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.exit_dialog.selected = None;
                self.quit_now();
            }
            KeyCode::Esc => self.choose_exit(ExitChoice::Stay),
            KeyCode::Enter => self.choose_exit(choices[selected]),
            KeyCode::Up => {
                self.exit_dialog.selected = Some((selected + choices.len() - 1) % choices.len());
            }
            KeyCode::Down | KeyCode::Tab => {
                self.exit_dialog.selected = Some((selected + 1) % choices.len());
            }
            KeyCode::Char(digit @ '1'..='9') if modifiers.is_empty() => {
                if let Some(choice) = choices.get(digit as usize - '1' as usize) {
                    self.choose_exit(*choice);
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn handle_exit_dialog_mouse(&mut self, mouse: MouseEvent) {
        if self.exit_dialog.selected.is_none()
            || mouse.kind != MouseEventKind::Down(MouseButton::Left)
        {
            return;
        }
        let clicked = crate::tui::ui::font_picker_index_at(mouse.column, mouse.row);
        if let Some(choice) = clicked.and_then(|index| ExitChoice::all(self.is_remote).get(index)) {
            self.choose_exit(*choice);
        }
    }

    fn choose_exit(&mut self, choice: ExitChoice) {
        self.exit_dialog.selected = None;
        match choice {
            ExitChoice::KeepRunning => self.quit_now(),
            ExitChoice::Stop if self.is_remote => {
                let tasks = self.running_tasks().map(|(_, id)| id.to_string()).collect();
                self.exit_dialog.to_stop = tasks;
            }
            ExitChoice::Stop => self.quit_now(),
            ExitChoice::Stay => {}
        }
    }

    /// The server answered a request to stop a task. The window closes after the last one,
    /// but stays when a task could not be stopped, so that the user learns about it.
    pub(super) fn exit_task_answered(&mut self, id: u64, failed: bool) {
        let Some((requests, _)) = &mut self.exit_dialog.stopping else {
            return;
        };
        let before = requests.len();
        requests.retain(|request| *request != id);
        if requests.len() == before {
            return;
        }
        let last = requests.is_empty();
        if failed {
            self.exit_dialog.stopping = None;
        } else if last {
            self.exit_dialog.stopping = None;
            self.quit_now();
        }
    }

    /// Do not wait forever for the server.
    pub(super) fn exit_dialog_tick(&mut self) -> bool {
        let late = |(_, since): &(Vec<u64>, Instant)| since.elapsed() > STOP_WITHIN;
        if !self.exit_dialog.stopping.as_ref().is_some_and(late) {
            return false;
        }
        self.exit_dialog.stopping = None;
        self.set_status_notice("The server did not confirm that the tasks stopped");
        true
    }
}

/// Stop the tasks if the user chose that since the last call.
pub(super) async fn run_exit_choice(app: &mut App, remote: &mut RemoteConnection) -> Result<()> {
    let tasks = std::mem::take(&mut app.exit_dialog.to_stop);
    if tasks.is_empty() {
        return Ok(());
    }
    app.set_status_notice(match tasks.len() {
        1 => "Stopping the task...".to_string(),
        count => format!("Stopping {count} tasks..."),
    });
    let mut requests = Vec::with_capacity(tasks.len());
    for task in tasks {
        requests.push(remote.cancel_background_task(&task).await?);
    }
    app.exit_dialog.stopping = Some((requests, Instant::now()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::create_test_app;

    fn app_with_tasks(is_remote: bool) -> App {
        let mut app = create_test_app();
        app.is_remote = is_remote;
        for (id, name) in [("bg_1", "npm run dev"), ("bg_2", "cargo watch")] {
            app.upsert_running_background_task(id.to_string(), name.to_string(), None);
        }
        assert!(!app.handle_quit_request());
        assert!(app.exit_dialog_view().is_some() && !app.should_quit);
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        assert!(app.handle_exit_dialog_key(code, KeyModifiers::NONE));
    }

    #[test]
    fn enter_keeps_the_tasks_and_escape_stays() {
        let mut app = app_with_tasks(true);
        press(&mut app, KeyCode::Esc);
        assert!(!app.should_quit && app.exit_dialog_view().is_none());
        app.quit_pending = None;
        assert!(!app.handle_quit_request());
        press(&mut app, KeyCode::Enter);
        assert!(app.should_quit && app.exit_dialog.to_stop.is_empty());
    }

    #[test]
    fn ctrl_c_twice_still_quits() {
        let mut app = app_with_tasks(true);
        assert!(app.handle_exit_dialog_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit && app.exit_dialog.to_stop.is_empty());
    }

    #[test]
    fn the_window_closes_after_the_last_task_stopped() {
        let mut app = app_with_tasks(true);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.exit_dialog.to_stop, ["bg_1", "bg_2"]);
        app.exit_dialog.stopping = Some((vec![5, 6], Instant::now()));
        app.exit_task_answered(4, true);
        app.exit_task_answered(5, false);
        assert!(!app.should_quit);
        app.exit_task_answered(6, false);
        assert!(app.should_quit);

        // A task that goes on is worth knowing.
        let mut app = app_with_tasks(true);
        app.exit_dialog.stopping = Some((vec![5, 6], Instant::now()));
        app.exit_task_answered(5, true);
        app.exit_task_answered(6, false);
        assert!(!app.should_quit);
    }

    #[test]
    fn without_a_server_tasks_can_not_go_on() {
        let mut app = app_with_tasks(false);
        let view = app.exit_dialog_view().unwrap();
        assert_eq!(view.choices, ["Exit and stop tasks", "Stay"]);
        press(&mut app, KeyCode::Char('2'));
        assert!(!app.should_quit);
    }

    #[test]
    fn the_choices_are_always_on_the_screen_and_can_be_clicked() {
        for (width, height) in [(100, 30), (60, 14), (40, 9)] {
            let mut app = app_with_tasks(true);
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| crate::tui::ui::draw(frame, &app))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = buffer
                .content
                .chunks(width.into())
                .map(|row| row.iter().map(|cell| cell.symbol()).collect())
                .collect();
            assert!(
                rows.iter().any(|row| row.contains("Exit and keep")),
                "{rows:#?}"
            );
            let row = rows.iter().position(|row| row.contains("3. Stay"));
            app.handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 6,
                row: row.unwrap_or_else(|| panic!("{rows:#?}")) as u16,
                modifiers: KeyModifiers::NONE,
            });
            assert!(!app.should_quit && app.exit_dialog_view().is_none());
        }
    }
}
