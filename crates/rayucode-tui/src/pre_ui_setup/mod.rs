//! Standalone pre-UI first-launch & Rayu Auth setup wizard.
//!
//! Runs BEFORE spawning the background daemon or launching the main CLI TUI.
//! Delegates OAuth and API-key execution to the shared `RayuAuthRunner`.

mod render;
mod state;

#[cfg(test)]
mod tests;

pub use state::{
    AuthPromptReason, AuthSubView, PreUiSetupConfig, PreUiSetupOutcome, PreUiSetupState,
    SetupEffect, SetupStep, ThemeChoice,
};

use crate::rayu_auth_ui::{RayuAuthOutcome, RayuAuthRunner};
use crate::tui::terminal_events::{MAX_RAW_DRAIN_READS_PER_WAKE, PasteBurst};
use anyhow::{Context, Result};
use crossterm::event::{self, Event};
use std::io::IsTerminal;
use std::time::{Duration, Instant};

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(80);

struct PreUiTerminalGuard {
    terminal: ratatui::DefaultTerminal,
    bracketed_paste: bool,
}

impl PreUiTerminalGuard {
    fn enter() -> Result<Self> {
        let terminal = rayucode_tui_style::init_terminal()
            .context("failed to initialize pre-UI setup terminal")?;
        let bracketed_paste = crate::tui::enable_bracketed_paste().is_ok();
        Ok(Self {
            terminal,
            bracketed_paste,
        })
    }

    fn draw(&mut self, state: &PreUiSetupState) -> Result<()> {
        self.terminal.draw(|frame| {
            render::render(frame, state);
            rayucode_tui_style::adapt_buffer_for_display(frame.buffer_mut());
        })?;
        Ok(())
    }
}

impl Drop for PreUiTerminalGuard {
    fn drop(&mut self) {
        if self.bracketed_paste
            && let Err(err) = crate::tui::disable_bracketed_paste()
        {
            crate::logging::warn(&format!(
                "failed to disable bracketed paste on pre-UI setup exit: {err}"
            ));
        }
        rayucode_tui_style::restore_terminal_quietly();
    }
}

/// Run the standalone pre-UI setup wizard in raw terminal mode.
///
/// Returns `PreUiSetupOutcome::Completed` when every required step finishes,
/// or `PreUiSetupOutcome::Cancelled` when the user exits via double `Ctrl+C`.
pub async fn run_pre_ui_setup(config: PreUiSetupConfig) -> Result<PreUiSetupOutcome> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!("Rayu setup requires an interactive terminal (stdin/stdout must be a TTY).");
    }

    let mut state = PreUiSetupState::new(config);
    if state.is_empty() {
        return Ok(PreUiSetupOutcome::Completed);
    }

    let mut guard = PreUiTerminalGuard::enter()?;
    let mut runner = RayuAuthRunner::new();
    let mut paste_burst = PasteBurst::for_platform();

    let outcome = 'setup: loop {
        guard.draw(&state)?;

        if let Some(auth_state) = state.current_auth_state_mut() {
            let auth_outcomes = runner.poll(auth_state);
            if let Some(done) = handle_auth_outcomes(&mut state, &mut runner, auth_outcomes) {
                break 'setup done;
            }
        }

        if let Some(done) = poll_terminal_events(&mut state, &mut runner, &mut paste_burst)? {
            break 'setup done;
        }
        state.tick(Instant::now());
        tokio::task::yield_now().await;
    };

    runner.cancel_all();
    drop(guard);
    Ok(outcome)
}

fn dispatch_terminal_event(
    event: Event,
    state: &mut PreUiSetupState,
    now: Instant,
) -> Vec<SetupEffect> {
    match event {
        Event::Key(key) => state.handle_key(key, now),
        Event::Paste(text) => state.handle_paste(&text),
        _ => Vec::new(),
    }
}

fn poll_terminal_events(
    state: &mut PreUiSetupState,
    runner: &mut RayuAuthRunner,
    paste_burst: &mut PasteBurst,
) -> Result<Option<PreUiSetupOutcome>> {
    let now = Instant::now();
    let poll_timeout = paste_burst
        .next_deadline()
        .map(|deadline| {
            deadline
                .saturating_duration_since(now)
                .min(EVENT_POLL_INTERVAL)
        })
        .unwrap_or(EVENT_POLL_INTERVAL);

    if event::poll(poll_timeout)? {
        let mut drained = 0usize;
        loop {
            let raw = event::read()?;
            paste_burst.push(raw, Instant::now());
            drained += 1;
            if drained >= MAX_RAW_DRAIN_READS_PER_WAKE || !event::poll(Duration::ZERO)? {
                break;
            }
        }
    }

    paste_burst.expire(Instant::now());
    while let Some(ev) = paste_burst.pop_ready() {
        let effects = dispatch_terminal_event(ev, state, Instant::now());
        if let Some(done) = apply_effects(effects, state, runner) {
            return Ok(Some(done));
        }
    }
    Ok(None)
}

fn apply_effects(
    effects: Vec<SetupEffect>,
    state: &mut PreUiSetupState,
    runner: &mut RayuAuthRunner,
) -> Option<PreUiSetupOutcome> {
    for effect in effects {
        match effect {
            SetupEffect::PreviewTheme(mode) => {
                rayucode_tui_style::set_theme_mode(mode);
            }
            SetupEffect::SaveTheme(choice) => {
                if let Err(err) = crate::config::Config::set_display_theme(choice.as_config_str()) {
                    crate::logging::warn(&format!(
                        "Could not persist display.theme='{}': {err}",
                        choice.as_config_str()
                    ));
                }
            }
            SetupEffect::Auth(auth_effect) => {
                if let Some(auth_state) = state.current_auth_state_mut() {
                    let outcomes = runner.apply_effects(auth_state, vec![auth_effect]);
                    if let Some(done) = handle_auth_outcomes(state, runner, outcomes) {
                        return Some(done);
                    }
                }
            }
            SetupEffect::Completed => return Some(PreUiSetupOutcome::Completed),
            SetupEffect::Cancelled => {
                runner.cancel_all();
                return Some(PreUiSetupOutcome::Cancelled);
            }
        }
    }
    None
}

fn handle_auth_outcomes(
    state: &mut PreUiSetupState,
    runner: &mut RayuAuthRunner,
    outcomes: Vec<RayuAuthOutcome>,
) -> Option<PreUiSetupOutcome> {
    for outcome in outcomes {
        if matches!(
            outcome,
            RayuAuthOutcome::SignedInOAuth { .. } | RayuAuthOutcome::SignedInApiKey { .. }
        ) {
            let next_effects = state.on_auth_completed();
            if let Some(done) = apply_effects(next_effects, state, runner) {
                return Some(done);
            }
        }
    }
    None
}
