//! Single async executor for Rayu OAuth login, API-key validation, and logout.
//!
//! Shared by both `pre_ui_setup` and the in-TUI `RayuAuthPanel` so task
//! cancellation, generation fencing, and main-thread credential persistence are
//! implemented in one place only.

use crate::rayu::{
    self, ApiKeyVerdict, PreparedRayuLogin, RayuAuthSnapshot, mask_api_key_preview,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::state::{LogoutScope, RayuAuthEffect, RayuAuthState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RayuAuthOutcome {
    SignedInOAuth {
        label: Option<String>,
    },
    SignedInApiKey {
        masked_preview: String,
        offline_unverified: bool,
    },
    SignedOut {
        summary: String,
        env_key_still_set: bool,
    },
    RunDiagnostics,
    Closed,
}

#[derive(Debug)]
enum AsyncAuthEvent {
    OAuthPrepared {
        generation: u64,
        url: String,
        browser_suppressed: bool,
    },
    OAuthSucceeded {
        generation: u64,
        label: Option<String>,
    },
    OAuthFailed {
        generation: u64,
        message: String,
    },
    ApiKeyValidated {
        generation: u64,
        key: String,
        verdict: ApiKeyVerdict,
    },
}

#[derive(Debug)]
pub struct RayuAuthRunner {
    tx: mpsc::UnboundedSender<AsyncAuthEvent>,
    rx: mpsc::UnboundedReceiver<AsyncAuthEvent>,
    oauth_task: Option<JoinHandle<()>>,
    oauth_generation: u64,
    apikey_task: Option<JoinHandle<()>>,
    apikey_generation: u64,
}

impl Default for RayuAuthRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl RayuAuthRunner {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx,
            oauth_task: None,
            oauth_generation: 0,
            apikey_task: None,
            apikey_generation: 0,
        }
    }

    pub fn cancel_all(&mut self) {
        abort_task(&mut self.oauth_task);
        self.oauth_generation = self.oauth_generation.wrapping_add(1);
        abort_task(&mut self.apikey_task);
        self.apikey_generation = self.apikey_generation.wrapping_add(1);
    }

    pub fn apply_effects(
        &mut self,
        state: &mut RayuAuthState,
        effects: Vec<RayuAuthEffect>,
    ) -> Vec<RayuAuthOutcome> {
        let mut outcomes = Vec::new();
        for effect in effects {
            match effect {
                RayuAuthEffect::StartOAuthLogin => self.start_oauth_login(state),
                RayuAuthEffect::SubmitCallbackUrl(url) => self.submit_callback_url(state, url),
                RayuAuthEffect::CancelOAuthLogin => {
                    abort_task(&mut self.oauth_task);
                    self.oauth_generation = self.oauth_generation.wrapping_add(1);
                }
                RayuAuthEffect::ValidateApiKey(key) => self.validate_api_key(state, key),
                RayuAuthEffect::SaveApiKeyOffline(key) => {
                    match rayu::activate_api_key(&key) {
                        Ok(_) => {
                            let masked = mask_api_key_preview(&key);
                            state.refresh_snapshot(RayuAuthSnapshot::load(), None);
                            outcomes.push(RayuAuthOutcome::SignedInApiKey {
                                masked_preview: masked,
                                offline_unverified: true,
                            });
                        }
                        Err(err) => {
                            let followups = state.on_api_key_result(
                                ApiKeyVerdict::Unavailable,
                                Some(format!("Could not save Rayu API key: {err}")),
                                Some(key),
                            );
                            debug_assert!(followups.is_empty());
                        }
                    }
                }
                RayuAuthEffect::CancelApiKeyValidation => {
                    abort_task(&mut self.apikey_task);
                    self.apikey_generation = self.apikey_generation.wrapping_add(1);
                }
                RayuAuthEffect::RequestClipboardPaste => {
                    if let Some(text) = crate::tui::app::read_clipboard_text()
                        && !text.is_empty()
                    {
                        let paste_effects = state.handle_paste(&text);
                        debug_assert!(paste_effects.is_empty());
                    }
                }
                RayuAuthEffect::PerformLogout(scope) => {
                    if let Some(outcome) = perform_logout(state, scope) {
                        outcomes.push(outcome);
                    }
                }
                RayuAuthEffect::RunDiagnostics => {
                    self.cancel_all();
                    outcomes.push(RayuAuthOutcome::RunDiagnostics);
                }
                RayuAuthEffect::RefreshSnapshot => {
                    crate::auth::AuthStatus::invalidate_cache();
                    state.refresh_snapshot(
                        RayuAuthSnapshot::load(),
                        Some("Account status refreshed.".to_string()),
                    );
                }
                RayuAuthEffect::AuthSucceeded => {}
                RayuAuthEffect::Closed => {
                    self.cancel_all();
                    outcomes.push(RayuAuthOutcome::Closed);
                }
            }
        }
        outcomes
    }

    pub fn poll(&mut self, state: &mut RayuAuthState) -> Vec<RayuAuthOutcome> {
        let mut outcomes = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                AsyncAuthEvent::OAuthPrepared {
                    generation,
                    url,
                    browser_suppressed,
                } if generation == self.oauth_generation => {
                    state.on_oauth_prepared(url, browser_suppressed);
                }
                AsyncAuthEvent::OAuthSucceeded { generation, label }
                    if generation == self.oauth_generation =>
                {
                    self.oauth_task = None;
                    crate::auth::AuthStatus::invalidate_cache();
                    state.refresh_snapshot(RayuAuthSnapshot::load(), None);
                    let effects = state.on_oauth_succeeded();
                    debug_assert!(!effects.is_empty());
                    outcomes.push(RayuAuthOutcome::SignedInOAuth { label });
                }
                AsyncAuthEvent::OAuthFailed {
                    generation,
                    message,
                } if generation == self.oauth_generation => {
                    self.oauth_task = None;
                    state.on_oauth_failed(message);
                }
                AsyncAuthEvent::ApiKeyValidated {
                    generation,
                    key,
                    verdict,
                } if generation == self.apikey_generation => {
                    self.apikey_task = None;
                    // Persist credentials strictly on the main loop AFTER
                    // verifying the generation is still active, so an `Esc`
                    // cancel can never race with disk writes.
                    let save_error = if verdict == ApiKeyVerdict::Valid {
                        match rayu::activate_api_key(&key) {
                            Ok(_) => None,
                            Err(err) => Some(format!("Could not save Rayu API key: {err}")),
                        }
                    } else {
                        None
                    };
                    let masked = mask_api_key_preview(&key);
                    let effects = state.on_api_key_result(verdict, save_error, Some(key));
                    if effects.contains(&RayuAuthEffect::AuthSucceeded) {
                        state.refresh_snapshot(RayuAuthSnapshot::load(), None);
                        outcomes.push(RayuAuthOutcome::SignedInApiKey {
                            masked_preview: masked,
                            offline_unverified: false,
                        });
                    }
                }
                _ => {}
            }
        }
        outcomes
    }

    fn start_oauth_login(&mut self, state: &mut RayuAuthState) {
        abort_task(&mut self.oauth_task);
        self.oauth_generation = self.oauth_generation.wrapping_add(1);
        let generation = self.oauth_generation;
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            state.on_oauth_failed("No async runtime available to start browser sign-in.".into());
            return;
        };
        let tx = self.tx.clone();
        let browser_suppressed = crate::auth::browser_suppressed(false);
        self.oauth_task = Some(handle.spawn(async move {
            let prepared = match PreparedRayuLogin::prepare().await {
                Ok(prepared) => prepared,
                Err(err) => {
                    send_event(
                        &tx,
                        AsyncAuthEvent::OAuthFailed {
                            generation,
                            message: err.to_string(),
                        },
                    );
                    return;
                }
            };
            let url = prepared.auth_url().to_string();
            send_event(
                &tx,
                AsyncAuthEvent::OAuthPrepared {
                    generation,
                    url,
                    browser_suppressed,
                },
            );
            if !browser_suppressed {
                prepared.open_browser();
            }
            match prepared.wait_and_exchange().await {
                Ok(user) => {
                    let label = user.email.or(user.display_name);
                    send_event(&tx, AsyncAuthEvent::OAuthSucceeded { generation, label });
                }
                Err(err) => {
                    send_event(
                        &tx,
                        AsyncAuthEvent::OAuthFailed {
                            generation,
                            message: err.to_string(),
                        },
                    );
                }
            }
        }));
    }

    fn submit_callback_url(&mut self, state: &mut RayuAuthState, callback_url: String) {
        abort_task(&mut self.oauth_task);
        self.oauth_generation = self.oauth_generation.wrapping_add(1);
        let generation = self.oauth_generation;
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            state.on_oauth_failed("No async runtime available to exchange callback URL.".into());
            return;
        };
        let tx = self.tx.clone();
        self.oauth_task = Some(handle.spawn(async move {
            match rayu::exchange_callback_url(&callback_url).await {
                Ok(user) => {
                    let label = user.email.or(user.display_name);
                    send_event(&tx, AsyncAuthEvent::OAuthSucceeded { generation, label });
                }
                Err(err) => {
                    send_event(
                        &tx,
                        AsyncAuthEvent::OAuthFailed {
                            generation,
                            message: err.to_string(),
                        },
                    );
                }
            }
        }));
    }

    fn validate_api_key(&mut self, state: &mut RayuAuthState, key: String) {
        abort_task(&mut self.apikey_task);
        self.apikey_generation = self.apikey_generation.wrapping_add(1);
        let generation = self.apikey_generation;
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let followups = state.on_api_key_result(
                ApiKeyVerdict::Unavailable,
                Some("No async runtime available to validate API key.".into()),
                Some(key),
            );
            debug_assert!(followups.is_empty());
            return;
        };
        let tx = self.tx.clone();
        self.apikey_task = Some(handle.spawn(async move {
            let verdict = rayu::validate_api_key(&key).await;
            send_event(
                &tx,
                AsyncAuthEvent::ApiKeyValidated {
                    generation,
                    key,
                    verdict,
                },
            );
        }));
    }
}

impl Drop for RayuAuthRunner {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

fn perform_logout(state: &mut RayuAuthState, scope: LogoutScope) -> Option<RayuAuthOutcome> {
    let result = match scope {
        LogoutScope::All => rayu::logout(),
        LogoutScope::SessionOnly => rayu::logout_session_only(),
        LogoutScope::ApiKeyOnly => rayu::logout_api_key(),
    };
    if let Err(err) = result {
        state.on_logout_failed(format!("Sign-out failed: {err}"));
        return None;
    }
    let after = RayuAuthSnapshot::load();
    let env_key_still_set = after.has_env_api_key();
    let summary = match scope {
        LogoutScope::All => {
            if env_key_still_set {
                "Signed out of Rayu. Note: RAYU_API_KEY is still set in your shell environment — run `unset RAYU_API_KEY` to clear it."
                    .to_string()
            } else {
                "Signed out of Rayu. Run /login whenever you're ready to sign back in.".to_string()
            }
        }
        LogoutScope::SessionOnly => {
            if let Some(masked) = after.saved_api_key_masked.as_deref() {
                format!("Signed out browser account. Saved API key ({masked}) remains active.")
            } else if env_key_still_set {
                "Signed out browser account. Shell $RAYU_API_KEY remains active.".to_string()
            } else {
                "Signed out browser account.".to_string()
            }
        }
        LogoutScope::ApiKeyOnly => {
            if let Some(who) = after.oauth_label() {
                format!(
                    "Cleared the saved RAYU_API_KEY from {}. Browser account ({who}) remains signed in.",
                    after.env_file_display
                )
            } else if env_key_still_set {
                format!(
                    "Cleared the saved RAYU_API_KEY from {}. Note: RAYU_API_KEY is still set in your shell environment.",
                    after.env_file_display
                )
            } else {
                format!(
                    "Cleared the saved RAYU_API_KEY from {}.",
                    after.env_file_display
                )
            }
        }
    };
    state.refresh_snapshot(after, None);
    Some(RayuAuthOutcome::SignedOut {
        summary,
        env_key_still_set,
    })
}

fn send_event(tx: &mpsc::UnboundedSender<AsyncAuthEvent>, event: AsyncAuthEvent) {
    if tx.send(event).is_err() {
        crate::logging::info("Rayu auth UI closed before async auth event arrived");
    }
}

fn abort_task(slot: &mut Option<JoinHandle<()>>) {
    if let Some(handle) = slot.take() {
        handle.abort();
    }
}
