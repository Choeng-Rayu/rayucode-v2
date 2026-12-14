//! Pure state machine for the standalone pre-UI first-launch & Rayu Auth wizard.
//!
//! Delegates the Rayu authentication step directly to the shared
//! `crate::rayu_auth_ui::RayuAuthState` so OAuth and API-key flows have a single
//! implementation across pre-UI setup and the in-TUI auth panel.

pub use crate::rayu_auth_ui::{AuthPromptReason, RayuAuthView as AuthSubView};

use crate::rayu::{ApiKeyVerdict, RayuAuthSnapshot};
use crate::rayu_auth_ui::{RayuAuthConfig, RayuAuthEffect, RayuAuthInitialView, RayuAuthState};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use rayucode_tui_style::ThemeMode;
use std::time::{Duration, Instant};

const CTRL_C_EXIT_WINDOW: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreUiSetupOutcome {
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    Auto,
    Dark,
    Light,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Dark, Self::Light];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::Auto,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (match terminal)",
            Self::Dark => "Dark mode",
            Self::Light => "Light mode",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "Follows your terminal background automatically",
            Self::Dark => "High-contrast dark palette (Rayu default)",
            Self::Light => "Adapted light-background palette",
        }
    }

    pub fn preview_mode(self, detected: ThemeMode) -> ThemeMode {
        match self {
            Self::Auto => detected,
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::Dark => 1,
            Self::Light => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreUiSetupConfig {
    pub include_theme: bool,
    pub include_auth: bool,
    pub include_security: bool,
    pub reason: AuthPromptReason,
    pub notice: Option<String>,
    pub initial_theme: ThemeChoice,
    pub detected_theme: ThemeMode,
}

#[derive(Debug, Clone)]
pub enum SetupStep {
    Theme { selected: usize },
    RayuAuth(RayuAuthState),
    Security,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupEffect {
    PreviewTheme(ThemeMode),
    SaveTheme(ThemeChoice),
    Auth(RayuAuthEffect),
    Completed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct PreUiSetupState {
    pub(crate) steps: Vec<SetupStep>,
    pub(crate) step_index: usize,
    pub(crate) detected_theme: ThemeMode,
    pub(crate) ctrl_c_armed_at: Option<Instant>,
}

impl PreUiSetupState {
    /// Construct the wizard with a frozen step list so mid-flow auth completion
    /// never shifts step indices.
    pub fn new(config: PreUiSetupConfig) -> Self {
        let mut steps = Vec::new();
        if config.include_theme {
            steps.push(SetupStep::Theme {
                selected: config.initial_theme.index(),
            });
        }
        if config.include_auth {
            let (auth_state, _) = RayuAuthState::new(RayuAuthConfig {
                dismissible: false,
                reason: Some(config.reason),
                notice: config.notice,
                initial_view: RayuAuthInitialView::Choose,
                snapshot: RayuAuthSnapshot::load(),
            });
            steps.push(SetupStep::RayuAuth(auth_state));
        }
        if config.include_security {
            steps.push(SetupStep::Security);
        }
        Self {
            steps,
            step_index: 0,
            detected_theme: config.detected_theme,
            ctrl_c_armed_at: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn current_step(&self) -> Option<&SetupStep> {
        self.steps.get(self.step_index)
    }

    pub fn current_auth_state_mut(&mut self) -> Option<&mut RayuAuthState> {
        match self.steps.get_mut(self.step_index) {
            Some(SetupStep::RayuAuth(auth)) => Some(auth),
            _ => None,
        }
    }

    pub fn ctrl_c_pending(&self) -> bool {
        self.ctrl_c_armed_at.is_some()
    }

    pub fn tick(&mut self, now: Instant) {
        if let Some(SetupStep::RayuAuth(auth)) = self.steps.get_mut(self.step_index) {
            auth.tick();
        }
        if let Some(armed_at) = self.ctrl_c_armed_at
            && now.saturating_duration_since(armed_at) >= CTRL_C_EXIT_WINDOW
        {
            self.ctrl_c_armed_at = None;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, now: Instant) -> Vec<SetupEffect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.handle_ctrl_c(now);
        }
        self.ctrl_c_armed_at = None;

        match self.steps.get_mut(self.step_index) {
            Some(SetupStep::Theme { .. }) => self.handle_theme_key(key),
            Some(SetupStep::RayuAuth(auth)) => {
                let auth_effects = auth.handle_key(key);
                self.map_auth_effects(auth_effects)
            }
            Some(SetupStep::Security) => self.handle_security_key(key),
            None => vec![SetupEffect::Completed],
        }
    }

    pub fn handle_paste(&mut self, pasted: &str) -> Vec<SetupEffect> {
        self.ctrl_c_armed_at = None;
        if let Some(SetupStep::RayuAuth(auth)) = self.steps.get_mut(self.step_index) {
            let auth_effects = auth.handle_paste(pasted);
            return self.map_auth_effects(auth_effects);
        }
        Vec::new()
    }

    pub fn on_oauth_prepared(&mut self, url: String, browser_suppressed: bool) {
        if let Some(auth) = self.current_auth_state_mut() {
            auth.on_oauth_prepared(url, browser_suppressed);
        }
    }

    pub fn on_oauth_failed(&mut self, message: String) {
        if let Some(auth) = self.current_auth_state_mut() {
            auth.on_oauth_failed(message);
        }
    }

    pub fn on_oauth_succeeded(&mut self) -> Vec<SetupEffect> {
        self.advance_step()
    }

    pub fn on_api_key_result(
        &mut self,
        verdict: ApiKeyVerdict,
        save_error: Option<String>,
    ) -> Vec<SetupEffect> {
        if let Some(auth) = self.current_auth_state_mut() {
            let effects = auth.on_api_key_result(verdict, save_error, None);
            return self.map_auth_effects(effects);
        }
        Vec::new()
    }

    pub fn on_auth_completed(&mut self) -> Vec<SetupEffect> {
        self.advance_step()
    }

    fn map_auth_effects(&mut self, auth_effects: Vec<RayuAuthEffect>) -> Vec<SetupEffect> {
        let mut out = Vec::new();
        for effect in auth_effects {
            match effect {
                RayuAuthEffect::AuthSucceeded => out.extend(self.advance_step()),
                RayuAuthEffect::Closed => {}
                other => out.push(SetupEffect::Auth(other)),
            }
        }
        out
    }

    fn handle_ctrl_c(&mut self, now: Instant) -> Vec<SetupEffect> {
        if let Some(armed_at) = self.ctrl_c_armed_at
            && now.saturating_duration_since(armed_at) < CTRL_C_EXIT_WINDOW
        {
            let mut effects = Vec::new();
            if let Some(SetupStep::RayuAuth(auth)) = self.current_step() {
                match auth.view {
                    AuthSubView::OAuthLogin { .. } => {
                        effects.push(SetupEffect::Auth(RayuAuthEffect::CancelOAuthLogin));
                    }
                    AuthSubView::ApiKeyInput { checking: true, .. } => {
                        effects.push(SetupEffect::Auth(RayuAuthEffect::CancelApiKeyValidation));
                    }
                    _ => {}
                }
            }
            effects.push(SetupEffect::Cancelled);
            return effects;
        }
        self.ctrl_c_armed_at = Some(now);
        Vec::new()
    }

    fn handle_theme_key(&mut self, key: KeyEvent) -> Vec<SetupEffect> {
        let Some(SetupStep::Theme { selected }) = self.steps.get_mut(self.step_index) else {
            return Vec::new();
        };
        let count = ThemeChoice::ALL.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = (*selected + count - 1) % count;
                let choice = ThemeChoice::ALL[*selected];
                vec![SetupEffect::PreviewTheme(
                    choice.preview_mode(self.detected_theme),
                )]
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1) % count;
                let choice = ThemeChoice::ALL[*selected];
                vec![SetupEffect::PreviewTheme(
                    choice.preview_mode(self.detected_theme),
                )]
            }
            KeyCode::Char('1') => {
                *selected = 0;
                vec![SetupEffect::PreviewTheme(
                    ThemeChoice::Auto.preview_mode(self.detected_theme),
                )]
            }
            KeyCode::Char('2') => {
                *selected = 1;
                vec![SetupEffect::PreviewTheme(ThemeMode::Dark)]
            }
            KeyCode::Char('3') => {
                *selected = 2;
                vec![SetupEffect::PreviewTheme(ThemeMode::Light)]
            }
            KeyCode::Enter => {
                let choice = ThemeChoice::ALL[*selected];
                let mut effects = vec![
                    SetupEffect::PreviewTheme(choice.preview_mode(self.detected_theme)),
                    SetupEffect::SaveTheme(choice),
                ];
                effects.extend(self.advance_step());
                effects
            }
            _ => Vec::new(),
        }
    }

    fn handle_security_key(&mut self, key: KeyEvent) -> Vec<SetupEffect> {
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => self.advance_step(),
            _ => Vec::new(),
        }
    }

    fn advance_step(&mut self) -> Vec<SetupEffect> {
        if self.step_index + 1 < self.steps.len() {
            self.step_index += 1;
            Vec::new()
        } else {
            self.step_index = self.steps.len();
            vec![SetupEffect::Completed]
        }
    }
}
