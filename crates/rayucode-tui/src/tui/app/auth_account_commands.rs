use super::*;

pub(crate) fn handle_removed_account_command(app: &mut App, trimmed: &str) -> bool {
    if crate::tui::is_ssh_remote() {
        return false;
    }
    let is_account = trimmed == "/account"
        || trimmed.starts_with("/account ")
        || trimmed == "/accounts"
        || trimmed.starts_with("/accounts ");
    if !is_account {
        return false;
    }
    app.push_display_message(DisplayMessage::system(
        "The /account command has been removed. Use /auth to check status or /logout to switch between RayuCode Auth and a Rayu API key."
            .to_string(),
    ));
    true
}

pub(crate) fn is_rayu_logout_reauth_command(trimmed: &str) -> bool {
    if crate::rayu::other_providers_enabled() || crate::tui::is_ssh_remote() {
        return false;
    }
    if trimmed == "/logout" {
        return true;
    }
    trimmed.strip_prefix("/logout ").is_some_and(|rest| {
        let target = rest.trim();
        matches!(target, "all" | "*" | "rayu" | "rayucode")
            || crate::rayu::is_rayu_api_key_alias(target)
    })
}

pub(crate) fn handle_auth_command(app: &mut App, trimmed: &str) -> bool {
    if handle_removed_account_command(app, trimmed) {
        return true;
    }

    if trimmed == "/auth" || trimmed == "/auth status" {
        if !crate::rayu::other_providers_enabled() {
            app.show_rayu_status();
        } else {
            app.show_auth_status();
        }
        return true;
    }

    if let Some(rest) = trimmed.strip_prefix("/auth doctor") {
        let provider_id = (!rest.trim().is_empty()).then(|| rest.trim().to_string());
        app.push_display_message(DisplayMessage::system(render_auth_doctor_markdown(
            provider_id.as_deref(),
        )));
        return true;
    }

    if trimmed == "/logout" {
        app.show_interactive_logout();
        return true;
    }

    if let Some(provider) = trimmed.strip_prefix("/logout ") {
        let target = provider.trim();
        if !crate::rayu::other_providers_enabled() {
            if matches!(target, "all" | "*" | "rayu" | "rayucode")
                || crate::rayu::is_rayu_api_key_alias(target)
            {
                app.trigger_rayu_logout_reauth();
            } else if crate::provider_catalog::is_known_other_provider_id(target) {
                app.push_display_message(DisplayMessage::error(
                    crate::rayu::other_providers_disabled_message().to_string(),
                ));
            } else {
                app.push_display_message(DisplayMessage::error(format!(
                    "Unknown provider '{}'. Use /logout to sign out of Rayu.",
                    target
                )));
            }
            return true;
        }
        if matches!(target, "all" | "*") {
            app.start_logout_all();
            return true;
        }
        if crate::rayu::is_rayu_api_key_alias(target) {
            app.trigger_rayu_logout_reauth();
            return true;
        }
        let providers = crate::provider_catalog::tui_login_providers();
        if let Some(provider) =
            crate::provider_catalog::resolve_login_selection(target, &providers)
        {
            app.start_logout_provider(provider);
        } else {
            let valid = providers
                .iter()
                .map(|provider| provider.id)
                .collect::<Vec<_>>()
                .join(", ");
            app.push_display_message(DisplayMessage::error(format!(
                "Unknown provider '{}'. Use: {}",
                target, valid
            )));
        }
        return true;
    }

    if trimmed == "/login" {
        if !crate::rayu::other_providers_enabled() && !crate::tui::is_ssh_remote() {
            app.push_display_message(DisplayMessage::system(
                "Rayu CLI uses one active sign-in at a time. Run /logout to sign out and choose RayuCode Auth or a Rayu API key."
                    .to_string(),
            ));
            return true;
        }
        app.show_interactive_login();
        return true;
    }

    if let Some(provider) = trimmed
        .strip_prefix("/login ")
        .or_else(|| trimmed.strip_prefix("/auth "))
    {
        if !crate::rayu::other_providers_enabled() && !crate::tui::is_ssh_remote() {
            let target = provider.trim();
            if crate::provider_catalog::is_known_other_provider_id(target) {
                app.push_display_message(DisplayMessage::error(
                    crate::rayu::other_providers_disabled_message().to_string(),
                ));
            } else {
                app.push_display_message(DisplayMessage::system(
                    "Rayu CLI uses one active sign-in at a time. Run /logout to sign out and choose RayuCode Auth or a Rayu API key."
                        .to_string(),
                ));
            }
            return true;
        }
        if crate::rayu::is_rayu_api_key_alias(provider) {
            app.start_rayu_api_key_login();
            return true;
        }
        let providers = crate::provider_catalog::tui_login_providers();
        if let Some(provider) =
            crate::provider_catalog::resolve_login_selection(provider, &providers)
        {
            app.start_login_provider(provider);
        } else {
            let valid = providers
                .iter()
                .map(|provider| provider.id)
                .collect::<Vec<_>>()
                .join(", ");
            app.push_display_message(DisplayMessage::error(format!(
                "Unknown provider '{}'. Use: {}",
                provider.trim(),
                valid
            )));
        }
        return true;
    }

    false
}

pub(crate) async fn handle_ssh_auth_doctor_remote(
    trimmed: &str,
    remote: &mut crate::tui::backend::RemoteConnection,
) -> anyhow::Result<bool> {
    if !crate::tui::is_ssh_remote() {
        return Ok(false);
    }
    let words: Vec<_> = trimmed.split_whitespace().collect();
    if words.get(0..2) == Some(&["/auth", "doctor"][..]) {
        let args = std::iter::once("doctor".to_string())
            .chain(words[2..].iter().map(|word| word.to_string()))
            .collect();
        remote.runtime_command("ssh_account", args).await?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) async fn handle_ssh_usage_command_remote(
    _app: &mut App,
    input: &str,
    remote: &mut crate::tui::backend::RemoteConnection,
) -> anyhow::Result<bool> {
    if !crate::tui::is_ssh_remote() {
        return Ok(false);
    }
    let mut words = input.split_whitespace();
    let operation = match words.next() {
        Some("/usage") => "usage",
        Some("/reset") => "reset",
        _ => return Ok(false),
    };
    remote
        .runtime_command(
            "ssh_account",
            std::iter::once(operation.to_string())
                .chain(words.map(str::to_string))
                .collect(),
        )
        .await?;
    Ok(true)
}

pub(crate) fn resolve_account_provider_descriptor(
    input: &str,
) -> Option<crate::provider_catalog::LoginProviderDescriptor> {
    crate::provider_catalog::resolve_login_provider(input)
}

pub(crate) fn save_openai_fast_setting_local(app: &mut App, enabled: bool) {
    // Persist an explicit "off" instead of clearing the key. `None` serializes
    // by removing `openai_service_tier` from config.toml entirely, which made
    // "/fast default off" look like it never saved anything (issue #506). The
    // OpenAI runtime already treats "off" as disabling the tier.
    let value = if enabled { "priority" } else { "off" };
    match crate::config::Config::set_openai_service_tier(Some(value)) {
        Ok(()) => {
            if let Err(err) = app.provider.set_service_tier(value) {
                crate::logging::warn(&format!("Failed to apply OpenAI service tier: {err}"));
            }
            let label = if enabled { "on" } else { "off" };
            app.set_status_notice(format!("Fast mode: {}", label));
            app.push_display_message(DisplayMessage::system(format!(
                "Saved OpenAI fast mode: {}.",
                label
            )));
        }
        Err(err) => app.push_display_message(DisplayMessage::error(format!(
            "Failed to save OpenAI fast mode: {}",
            err
        ))),
    }
}

#[path = "auth_account_commands/diagnostics.rs"]
mod diagnostics;
pub(crate) use diagnostics::render_auth_doctor_markdown;

impl App {
    pub(crate) fn handle_login_picker_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> anyhow::Result<()> {
        use crate::tui::login_picker::OverlayAction;

        let action = {
            let Some(picker_cell) = self.login_picker_overlay.as_ref() else {
                return Ok(());
            };
            let mut picker = picker_cell.borrow_mut();
            picker.handle_overlay_key(code, modifiers)?
        };

        match action {
            OverlayAction::Continue => {}
            OverlayAction::Close => {
                self.login_picker_overlay = None;
            }
            OverlayAction::Execute(provider) => {
                self.login_picker_overlay = None;
                if !crate::rayu::other_providers_enabled()
                    && !matches!(
                        provider.target,
                        crate::provider_catalog::LoginProviderTarget::Rayu
                    )
                {
                    self.push_display_message(DisplayMessage::error(
                        crate::rayu::other_providers_disabled_message().to_string(),
                    ));
                    return Ok(());
                }
                self.start_login_provider(provider);
            }
        }
        Ok(())
    }

    pub(in crate::tui::app) fn cancel_cancellable_pending_login(&mut self) -> bool {
        let cancellable = matches!(
            self.pending_login.as_ref(),
            Some(pending)
                if !matches!(
                    pending,
                    PendingLogin::Exchanging { .. }
                        | PendingLogin::RayuApiKeyValidating
                        | PendingLogin::Remote
                )
        );
        if !cancellable {
            return false;
        }
        if let Some(pending) = self.pending_login.take() {
            self.handle_login_input(pending, "/cancel".to_string());
        }
        true
    }

    pub(in crate::tui::app) fn rayu_api_key_pending_login() -> PendingLogin {
        PendingLogin::ApiKeyProfile {
            provider_id: "rayu".to_string(),
            provider: "Rayu".to_string(),
            auth_method: "api_key".to_string(),
            docs_url: crate::rayu::api_keys_url(),
            env_file: "rayu.env".to_string(),
            key_name: crate::rayu::RAYU_API_KEY_ENV.to_string(),
            default_model: None,
            endpoint: None,
            api_key_optional: false,
            openai_compatible_profile: None,
        }
    }

    pub(in crate::tui::app) fn rearm_rayu_api_key_pending_login(&mut self) {
        self.pending_login = Some(Self::rayu_api_key_pending_login());
    }
}
