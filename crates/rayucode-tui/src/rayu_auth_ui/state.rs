//! Pure, deterministic state machine for Rayu authentication flows.
//!
//! Shared between the pre-UI setup wizard (`dismissible = false`) and the
//! in-TUI docked auth panel (`dismissible = true`). Performs no I/O or task
//! spawning directly; instead returns `RayuAuthEffect` values executed by
//! `RayuAuthRunner`.

use crate::rayu::{
    ApiKeyVerdict, RAYU_API_KEY_PREFIX, RayuAuthSnapshot, api_key_verdict_message,
    normalize_api_key_input,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPromptReason {
    FirstRun,
    MissingCredentials,
    RelaunchInvalidKey,
    RelaunchNoCredit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RayuAuthInitialView {
    Choose,
    OAuthLogin,
    ApiKeyInput,
    Logout,
    AccountHub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoutScope {
    All,
    SessionOnly,
    ApiKeyOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogoutOption {
    SignOutAll { label: String, detail: String },
    SignOutSessionOnly { label: String, detail: String },
    RemoveSavedApiKey { label: String, detail: String },
    SwitchToApiKey,
    SwitchToBrowserAccount,
    SignInNow,
}

impl LogoutOption {
    pub fn title(&self) -> &str {
        match self {
            Self::SignOutAll { label, .. }
            | Self::SignOutSessionOnly { label, .. }
            | Self::RemoveSavedApiKey { label, .. } => label,
            Self::SwitchToApiKey => "Switch to a Rayu API key instead",
            Self::SwitchToBrowserAccount => "Sign in with browser account instead",
            Self::SignInNow => "Sign in to Rayu now",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::SignOutAll { detail, .. }
            | Self::SignOutSessionOnly { detail, .. }
            | Self::RemoveSavedApiKey { detail, .. } => detail,
            Self::SwitchToApiKey => "Paste a rayu_sk_live_ key and replace current browser sign-in",
            Self::SwitchToBrowserAccount => "Browser OAuth takes priority over API keys",
            Self::SignInNow => "Choose browser sign-in or Rayu API key",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountHubAction {
    SignInOAuth,
    SetApiKey,
    OpenLogout,
    RunDiagnostics,
    RefreshStatus,
}

impl AccountHubAction {
    pub fn title(self, snapshot: &RayuAuthSnapshot) -> &'static str {
        match self {
            Self::SignInOAuth if snapshot.has_oauth_session => "Switch browser account (OAuth)",
            Self::SignInOAuth => "Sign in with browser account (OAuth)",
            Self::SetApiKey if snapshot.has_saved_api_key() => "Update saved Rayu API key",
            Self::SetApiKey => "Use a Rayu API key",
            Self::OpenLogout => "Sign out or remove credentials…",
            Self::RunDiagnostics => "Diagnose authentication (/auth doctor)",
            Self::RefreshStatus => "Refresh account status",
        }
    }

    pub fn detail(self, snapshot: &RayuAuthSnapshot) -> &'static str {
        match self {
            Self::SignInOAuth => "Full account, plan & credits via rayucode.com",
            Self::SetApiKey => "Masked entry, validated and saved to rayu.env",
            Self::OpenLogout if snapshot.has_env_api_key() => {
                "Clear saved credentials (shell $RAYU_API_KEY requires unset)"
            }
            Self::OpenLogout => "Sign out browser session and/or remove saved API key",
            Self::RunDiagnostics => "Check session, API key, endpoints & token state",
            Self::RefreshStatus => "Reload credential state from disk and environment",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RayuAuthView {
    Choose {
        selected: usize,
        error: Option<String>,
        esc_hint: bool,
    },
    OAuthLogin {
        auth_url: Option<String>,
        browser_suppressed: bool,
        callback_input: String,
        cursor: usize,
        status: String,
        error: Option<String>,
        exchanging_callback: bool,
    },
    ApiKeyInput {
        input: String,
        cursor: usize,
        checking: bool,
        unavailable_key: Option<String>,
        error: Option<String>,
    },
    Logout {
        selected: usize,
        options: Vec<LogoutOption>,
        error: Option<String>,
    },
    AccountHub {
        selected: usize,
        actions: Vec<AccountHubAction>,
        notice: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RayuAuthEffect {
    StartOAuthLogin,
    SubmitCallbackUrl(String),
    CancelOAuthLogin,
    ValidateApiKey(String),
    SaveApiKeyOffline(String),
    CancelApiKeyValidation,
    RequestClipboardPaste,
    PerformLogout(LogoutScope),
    RunDiagnostics,
    RefreshSnapshot,
    AuthSucceeded,
    Closed,
}

#[derive(Debug, Clone)]
pub struct RayuAuthConfig {
    pub dismissible: bool,
    pub reason: Option<AuthPromptReason>,
    pub notice: Option<String>,
    pub initial_view: RayuAuthInitialView,
    pub snapshot: RayuAuthSnapshot,
}

#[derive(Debug, Clone)]
pub struct RayuAuthState {
    pub view: RayuAuthView,
    pub dismissible: bool,
    pub reason: Option<AuthPromptReason>,
    pub notice: Option<String>,
    pub snapshot: RayuAuthSnapshot,
    pub spinner_tick: usize,
    choose_return_view: ChooseReturnTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChooseReturnTarget {
    Choose,
    AccountHub,
}

impl RayuAuthState {
    pub fn new(config: RayuAuthConfig) -> (Self, Vec<RayuAuthEffect>) {
        let mut initial_effects = Vec::new();
        let (view, choose_return_view) = match config.initial_view {
            RayuAuthInitialView::Choose => (
                RayuAuthView::Choose {
                    selected: 0,
                    error: None,
                    esc_hint: false,
                },
                ChooseReturnTarget::Choose,
            ),
            RayuAuthInitialView::OAuthLogin => {
                initial_effects.push(RayuAuthEffect::StartOAuthLogin);
                (new_oauth_view(), ChooseReturnTarget::Choose)
            }
            RayuAuthInitialView::ApiKeyInput => (new_api_key_view(), ChooseReturnTarget::Choose),
            RayuAuthInitialView::Logout => (
                new_logout_view(&config.snapshot),
                ChooseReturnTarget::Choose,
            ),
            RayuAuthInitialView::AccountHub => (
                new_account_hub_view(&config.snapshot, None),
                ChooseReturnTarget::AccountHub,
            ),
        };
        let state = Self {
            view,
            dismissible: config.dismissible,
            reason: config.reason,
            notice: config.notice,
            snapshot: config.snapshot,
            spinner_tick: 0,
            choose_return_view,
        };
        (state, initial_effects)
    }

    pub fn spinner_char(&self) -> char {
        const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        FRAMES[self.spinner_tick % FRAMES.len()]
    }

    pub fn tick(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    pub fn choose_option_count(&self) -> usize {
        if self.dismissible && self.snapshot.is_signed_in() {
            3
        } else {
            2
        }
    }

    pub fn refresh_snapshot(&mut self, snapshot: RayuAuthSnapshot, notice: Option<String>) {
        self.snapshot = snapshot;
        match &mut self.view {
            RayuAuthView::Logout {
                selected, options, ..
            } => {
                *options = build_logout_options(&self.snapshot);
                if *selected >= options.len() {
                    *selected = 0;
                }
            }
            RayuAuthView::AccountHub {
                selected,
                actions,
                notice: hub_notice,
            } => {
                *actions = build_account_hub_actions(&self.snapshot);
                if *selected >= actions.len() {
                    *selected = 0;
                }
                if notice.is_some() {
                    *hub_notice = notice;
                }
            }
            _ => {}
        }
    }

    pub fn on_oauth_prepared(&mut self, url: String, browser_suppressed: bool) {
        if let RayuAuthView::OAuthLogin {
            auth_url,
            browser_suppressed: suppressed,
            status,
            error,
            ..
        } = &mut self.view
        {
            *auth_url = Some(url);
            *suppressed = browser_suppressed;
            *error = None;
            *status = if browser_suppressed {
                "Open this URL in your browser to sign in:".to_string()
            } else {
                "Opening your browser to sign in…".to_string()
            };
        }
    }

    pub fn on_oauth_failed(&mut self, message: String) {
        if let RayuAuthView::OAuthLogin {
            status,
            error,
            exchanging_callback,
            ..
        } = &mut self.view
        {
            *exchanging_callback = false;
            *status = "Sign-in did not complete.".to_string();
            *error = Some(message);
        }
    }

    pub fn on_oauth_succeeded(&mut self) -> Vec<RayuAuthEffect> {
        vec![RayuAuthEffect::AuthSucceeded]
    }

    pub fn on_api_key_result(
        &mut self,
        verdict: ApiKeyVerdict,
        save_error: Option<String>,
        checked_key: Option<String>,
    ) -> Vec<RayuAuthEffect> {
        if verdict == ApiKeyVerdict::Valid && save_error.is_none() {
            return vec![RayuAuthEffect::AuthSucceeded];
        }
        if let RayuAuthView::ApiKeyInput {
            checking,
            unavailable_key,
            error,
            ..
        } = &mut self.view
        {
            *checking = false;
            if verdict == ApiKeyVerdict::Unavailable && save_error.is_none() {
                *unavailable_key = checked_key;
                *error = Some(
                    "Could not reach the Rayu gateway to verify this key. Press Enter to retry or S to save anyway (will verify on first request)."
                        .to_string(),
                );
            } else {
                *unavailable_key = None;
                *error = save_error
                    .or_else(|| api_key_verdict_message(verdict).map(ToString::to_string));
            }
        }
        Vec::new()
    }

    pub fn on_logout_failed(&mut self, message: String) {
        if let RayuAuthView::Logout { error, .. } = &mut self.view {
            *error = Some(message);
        }
    }

    pub fn handle_paste(&mut self, pasted: &str) -> Vec<RayuAuthEffect> {
        let cleaned = sanitize_pasted_single_line(pasted);
        if cleaned.is_empty() {
            return Vec::new();
        }
        match &mut self.view {
            RayuAuthView::ApiKeyInput {
                input,
                cursor,
                checking,
                unavailable_key,
                error,
            } if !*checking => {
                insert_str_at_cursor(input, cursor, &cleaned);
                *unavailable_key = None;
                *error = None;
            }
            RayuAuthView::OAuthLogin {
                callback_input,
                cursor,
                exchanging_callback,
                error,
                ..
            } if !*exchanging_callback => {
                insert_str_at_cursor(callback_input, cursor, &cleaned);
                *error = None;
            }
            _ => {}
        }
        Vec::new()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<RayuAuthEffect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        match &self.view {
            RayuAuthView::Choose { .. } => self.handle_choose_key(key),
            RayuAuthView::OAuthLogin { .. } => self.handle_oauth_key(key),
            RayuAuthView::ApiKeyInput { .. } => self.handle_api_key_key(key),
            RayuAuthView::Logout { .. } => self.handle_logout_key(key),
            RayuAuthView::AccountHub { .. } => self.handle_account_hub_key(key),
        }
    }

    fn return_from_subview(&mut self, choose_selected: usize) {
        self.view = match self.choose_return_view {
            ChooseReturnTarget::AccountHub => new_account_hub_view(&self.snapshot, None),
            ChooseReturnTarget::Choose => RayuAuthView::Choose {
                selected: choose_selected.min(self.choose_option_count().saturating_sub(1)),
                error: None,
                esc_hint: false,
            },
        };
    }

    fn handle_choose_key(&mut self, key: KeyEvent) -> Vec<RayuAuthEffect> {
        let count = self.choose_option_count();
        let RayuAuthView::Choose {
            selected,
            error,
            esc_hint,
        } = &mut self.view
        else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = (*selected + count - 1) % count;
                *esc_hint = false;
                Vec::new()
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1) % count;
                *esc_hint = false;
                Vec::new()
            }
            KeyCode::Char('1') => {
                *error = None;
                self.view = new_oauth_view();
                vec![RayuAuthEffect::StartOAuthLogin]
            }
            KeyCode::Char('2') => {
                *error = None;
                self.view = new_api_key_view();
                Vec::new()
            }
            KeyCode::Char('3') if count >= 3 => {
                *error = None;
                self.view = new_logout_view(&self.snapshot);
                Vec::new()
            }
            KeyCode::Enter => {
                let chosen = *selected;
                *error = None;
                match chosen {
                    0 => {
                        self.view = new_oauth_view();
                        vec![RayuAuthEffect::StartOAuthLogin]
                    }
                    1 => {
                        self.view = new_api_key_view();
                        Vec::new()
                    }
                    _ => {
                        self.view = new_logout_view(&self.snapshot);
                        Vec::new()
                    }
                }
            }
            KeyCode::Esc => {
                if self.dismissible {
                    vec![RayuAuthEffect::Closed]
                } else {
                    *esc_hint = true;
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn handle_oauth_key(&mut self, key: KeyEvent) -> Vec<RayuAuthEffect> {
        let RayuAuthView::OAuthLogin {
            callback_input,
            cursor,
            status,
            error,
            exchanging_callback,
            ..
        } = &mut self.view
        else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                self.return_from_subview(0);
                vec![RayuAuthEffect::CancelOAuthLogin]
            }
            KeyCode::Left if !*exchanging_callback => {
                move_cursor_left(callback_input, cursor);
                Vec::new()
            }
            KeyCode::Right if !*exchanging_callback => {
                move_cursor_right(callback_input, cursor);
                Vec::new()
            }
            KeyCode::Home if !*exchanging_callback => {
                *cursor = 0;
                Vec::new()
            }
            KeyCode::End if !*exchanging_callback => {
                *cursor = callback_input.len();
                Vec::new()
            }
            KeyCode::Backspace if !*exchanging_callback => {
                backspace_at_cursor(callback_input, cursor);
                *error = None;
                Vec::new()
            }
            KeyCode::Delete if !*exchanging_callback => {
                delete_at_cursor(callback_input, *cursor);
                *error = None;
                Vec::new()
            }
            KeyCode::Char('u')
                if key.modifiers.contains(KeyModifiers::CONTROL) && !*exchanging_callback =>
            {
                callback_input.clear();
                *cursor = 0;
                *error = None;
                Vec::new()
            }
            KeyCode::Char('v' | 'V')
                if is_paste_shortcut(key.modifiers) && !*exchanging_callback =>
            {
                vec![RayuAuthEffect::RequestClipboardPaste]
            }
            KeyCode::Enter if !*exchanging_callback => {
                let trimmed = callback_input.trim().to_string();
                let normalized_key = normalize_api_key_input(&trimmed);
                if normalized_key.starts_with(RAYU_API_KEY_PREFIX) {
                    self.view = RayuAuthView::ApiKeyInput {
                        cursor: normalized_key.len(),
                        input: normalized_key.clone(),
                        checking: true,
                        unavailable_key: None,
                        error: None,
                    };
                    vec![
                        RayuAuthEffect::CancelOAuthLogin,
                        RayuAuthEffect::ValidateApiKey(normalized_key),
                    ]
                } else if !trimmed.is_empty() {
                    *exchanging_callback = true;
                    *error = None;
                    *status = "Completing sign-in from pasted callback URL…".to_string();
                    vec![RayuAuthEffect::SubmitCallbackUrl(trimmed)]
                } else if error.is_some() {
                    self.view = new_oauth_view();
                    vec![RayuAuthEffect::StartOAuthLogin]
                } else {
                    Vec::new()
                }
            }
            KeyCode::Char(ch)
                if !*exchanging_callback
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                insert_char_at_cursor(callback_input, cursor, ch);
                *error = None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_api_key_key(&mut self, key: KeyEvent) -> Vec<RayuAuthEffect> {
        let RayuAuthView::ApiKeyInput {
            input,
            cursor,
            checking,
            unavailable_key,
            error,
        } = &mut self.view
        else {
            return Vec::new();
        };
        if *checking {
            if key.code == KeyCode::Esc {
                self.return_from_subview(1);
                return vec![RayuAuthEffect::CancelApiKeyValidation];
            }
            return Vec::new();
        }
        if matches!(key.code, KeyCode::Char('s' | 'S'))
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
            && let Some(offline_key) = unavailable_key.take()
        {
            *error = None;
            return vec![RayuAuthEffect::SaveApiKeyOffline(offline_key)];
        }
        match key.code {
            KeyCode::Esc => {
                self.return_from_subview(1);
                Vec::new()
            }
            KeyCode::Left => {
                move_cursor_left(input, cursor);
                Vec::new()
            }
            KeyCode::Right => {
                move_cursor_right(input, cursor);
                Vec::new()
            }
            KeyCode::Home => {
                *cursor = 0;
                Vec::new()
            }
            KeyCode::End => {
                *cursor = input.len();
                Vec::new()
            }
            KeyCode::Backspace => {
                backspace_at_cursor(input, cursor);
                *unavailable_key = None;
                *error = None;
                Vec::new()
            }
            KeyCode::Delete => {
                delete_at_cursor(input, *cursor);
                *unavailable_key = None;
                *error = None;
                Vec::new()
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
                *cursor = 0;
                *unavailable_key = None;
                *error = None;
                Vec::new()
            }
            KeyCode::Char('v' | 'V') if is_paste_shortcut(key.modifiers) => {
                vec![RayuAuthEffect::RequestClipboardPaste]
            }
            KeyCode::Enter => {
                let normalized = normalize_api_key_input(input);
                if normalized.is_empty() {
                    *unavailable_key = None;
                    *error = Some(format!(
                        "Paste your Rayu API key (starts with '{RAYU_API_KEY_PREFIX}')."
                    ));
                    return Vec::new();
                }
                if !normalized.starts_with(RAYU_API_KEY_PREFIX) {
                    *unavailable_key = None;
                    *error = Some(format!(
                        "Rayu API keys start with '{RAYU_API_KEY_PREFIX}'."
                    ));
                    return Vec::new();
                }
                *checking = true;
                *unavailable_key = None;
                *error = None;
                vec![RayuAuthEffect::ValidateApiKey(normalized)]
            }
            KeyCode::Char(ch)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                insert_char_at_cursor(input, cursor, ch);
                *unavailable_key = None;
                *error = None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_logout_key(&mut self, key: KeyEvent) -> Vec<RayuAuthEffect> {
        let RayuAuthView::Logout {
            selected,
            options,
            error,
        } = &mut self.view
        else {
            return Vec::new();
        };
        let count = options.len().max(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = (*selected + count - 1) % count;
                Vec::new()
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1) % count;
                Vec::new()
            }
            KeyCode::Char(ch @ '1'..='9') => {
                let idx = (ch as usize).saturating_sub('1' as usize);
                if let Some(option) = options.get(idx).cloned() {
                    *error = None;
                    self.activate_logout_option(option)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Enter => {
                if let Some(option) = options.get(*selected).cloned() {
                    *error = None;
                    self.activate_logout_option(option)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Esc => {
                if self.choose_return_view == ChooseReturnTarget::AccountHub {
                    self.view = new_account_hub_view(&self.snapshot, None);
                    Vec::new()
                } else if self.dismissible {
                    vec![RayuAuthEffect::Closed]
                } else {
                    self.return_from_subview(0);
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn activate_logout_option(&mut self, option: LogoutOption) -> Vec<RayuAuthEffect> {
        match option {
            LogoutOption::SignOutAll { .. } => {
                vec![RayuAuthEffect::PerformLogout(LogoutScope::All)]
            }
            LogoutOption::SignOutSessionOnly { .. } => {
                vec![RayuAuthEffect::PerformLogout(LogoutScope::SessionOnly)]
            }
            LogoutOption::RemoveSavedApiKey { .. } => {
                vec![RayuAuthEffect::PerformLogout(LogoutScope::ApiKeyOnly)]
            }
            LogoutOption::SwitchToApiKey => {
                self.view = new_api_key_view();
                Vec::new()
            }
            LogoutOption::SwitchToBrowserAccount => {
                self.view = new_oauth_view();
                vec![RayuAuthEffect::StartOAuthLogin]
            }
            LogoutOption::SignInNow => {
                self.view = RayuAuthView::Choose {
                    selected: 0,
                    error: None,
                    esc_hint: false,
                };
                Vec::new()
            }
        }
    }

    fn handle_account_hub_key(&mut self, key: KeyEvent) -> Vec<RayuAuthEffect> {
        let RayuAuthView::AccountHub {
            selected,
            actions,
            notice,
        } = &mut self.view
        else {
            return Vec::new();
        };
        let count = actions.len().max(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *selected = (*selected + count - 1) % count;
                *notice = None;
                Vec::new()
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1) % count;
                *notice = None;
                Vec::new()
            }
            KeyCode::Char(ch @ '1'..='9') => {
                let idx = (ch as usize).saturating_sub('1' as usize);
                if let Some(&action) = actions.get(idx) {
                    self.activate_account_hub_action(action)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Enter => {
                if let Some(&action) = actions.get(*selected) {
                    self.activate_account_hub_action(action)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Esc => {
                if self.dismissible {
                    vec![RayuAuthEffect::Closed]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn activate_account_hub_action(&mut self, action: AccountHubAction) -> Vec<RayuAuthEffect> {
        match action {
            AccountHubAction::SignInOAuth => {
                self.view = new_oauth_view();
                vec![RayuAuthEffect::StartOAuthLogin]
            }
            AccountHubAction::SetApiKey => {
                self.view = new_api_key_view();
                Vec::new()
            }
            AccountHubAction::OpenLogout => {
                self.view = new_logout_view(&self.snapshot);
                Vec::new()
            }
            AccountHubAction::RunDiagnostics => vec![RayuAuthEffect::RunDiagnostics],
            AccountHubAction::RefreshStatus => vec![RayuAuthEffect::RefreshSnapshot],
        }
    }
}

fn new_oauth_view() -> RayuAuthView {
    RayuAuthView::OAuthLogin {
        auth_url: None,
        browser_suppressed: false,
        callback_input: String::new(),
        cursor: 0,
        status: "Starting local sign-in callback…".to_string(),
        error: None,
        exchanging_callback: false,
    }
}

fn new_api_key_view() -> RayuAuthView {
    RayuAuthView::ApiKeyInput {
        input: String::new(),
        cursor: 0,
        checking: false,
        unavailable_key: None,
        error: None,
    }
}

fn new_logout_view(snapshot: &RayuAuthSnapshot) -> RayuAuthView {
    RayuAuthView::Logout {
        selected: 0,
        options: build_logout_options(snapshot),
        error: None,
    }
}

fn new_account_hub_view(snapshot: &RayuAuthSnapshot, notice: Option<String>) -> RayuAuthView {
    RayuAuthView::AccountHub {
        selected: 0,
        actions: build_account_hub_actions(snapshot),
        notice,
    }
}

pub(crate) fn build_logout_options(snapshot: &RayuAuthSnapshot) -> Vec<LogoutOption> {
    let mut options = Vec::new();
    match (snapshot.has_oauth_session, snapshot.saved_api_key_masked.as_deref()) {
        (true, Some(masked)) => {
            let who = snapshot.oauth_label().unwrap_or("browser account");
            options.push(LogoutOption::SignOutAll {
                label: "Sign out of everything".to_string(),
                detail: format!("Removes browser session ({who}) and saved API key ({masked})"),
            });
            options.push(LogoutOption::SignOutSessionOnly {
                label: format!("Sign out browser account ({who})"),
                detail: format!("Keeps saved API key ({masked}) active"),
            });
            options.push(LogoutOption::RemoveSavedApiKey {
                label: format!("Remove saved API key ({masked})"),
                detail: format!("Keeps browser session ({who}) signed in"),
            });
        }
        (true, None) => {
            let who = snapshot.oauth_label().unwrap_or("browser account");
            options.push(LogoutOption::SignOutAll {
                label: format!("Sign out browser account ({who})"),
                detail: "Clears local Rayu session and account caches".to_string(),
            });
            options.push(LogoutOption::SwitchToApiKey);
        }
        (false, Some(masked)) => {
            options.push(LogoutOption::RemoveSavedApiKey {
                label: format!("Remove saved API key ({masked})"),
                detail: format!("Deletes RAYU_API_KEY from {}", snapshot.env_file_display),
            });
            options.push(LogoutOption::SwitchToBrowserAccount);
        }
        (false, None) => {
            if snapshot.has_env_api_key() {
                options.push(LogoutOption::SwitchToBrowserAccount);
            } else {
                options.push(LogoutOption::SignInNow);
            }
        }
    }
    options
}

pub(crate) fn build_account_hub_actions(snapshot: &RayuAuthSnapshot) -> Vec<AccountHubAction> {
    let mut actions = vec![AccountHubAction::SignInOAuth, AccountHubAction::SetApiKey];
    if snapshot.is_signed_in() || snapshot.has_saved_api_key() {
        actions.push(AccountHubAction::OpenLogout);
    }
    actions.push(AccountHubAction::RunDiagnostics);
    actions.push(AccountHubAction::RefreshStatus);
    actions
}

fn is_paste_shortcut(modifiers: KeyModifiers) -> bool {
    modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

fn sanitize_pasted_single_line(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '\t'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn clamp_cursor(buf: &str, cursor: usize) -> usize {
    let mut clamped = cursor.min(buf.len());
    while clamped > 0 && !buf.is_char_boundary(clamped) {
        clamped -= 1;
    }
    clamped
}

fn insert_char_at_cursor(buf: &mut String, cursor: &mut usize, ch: char) {
    let pos = clamp_cursor(buf, *cursor);
    buf.insert(pos, ch);
    *cursor = pos + ch.len_utf8();
}

fn insert_str_at_cursor(buf: &mut String, cursor: &mut usize, text: &str) {
    let pos = clamp_cursor(buf, *cursor);
    buf.insert_str(pos, text);
    *cursor = pos + text.len();
}

fn backspace_at_cursor(buf: &mut String, cursor: &mut usize) {
    let pos = clamp_cursor(buf, *cursor);
    if pos == 0 {
        *cursor = 0;
        return;
    }
    if let Some((prev, _)) = buf[..pos].char_indices().next_back() {
        buf.drain(prev..pos);
        *cursor = prev;
    }
}

fn delete_at_cursor(buf: &mut String, cursor: usize) {
    let pos = clamp_cursor(buf, cursor);
    if let Some(ch) = buf[pos..].chars().next() {
        buf.drain(pos..pos + ch.len_utf8());
    }
}

fn move_cursor_left(buf: &str, cursor: &mut usize) {
    let pos = clamp_cursor(buf, *cursor);
    if let Some((prev, _)) = buf[..pos].char_indices().next_back() {
        *cursor = prev;
    }
}

fn move_cursor_right(buf: &str, cursor: &mut usize) {
    let pos = clamp_cursor(buf, *cursor);
    if let Some(ch) = buf[pos..].chars().next() {
        *cursor = pos + ch.len_utf8();
    }
}
