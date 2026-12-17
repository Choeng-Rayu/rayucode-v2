use super::*;

impl App {
    /// `/auth` (Rayu-only): local single-auth credential snapshot plus a live
    /// credits card fetched from the gateway in the background.
    pub(in crate::tui::app) fn show_rayu_status(&mut self) {
        let snapshot = crate::rayu::RayuAuthSnapshot::load();
        let has_credentials = snapshot.is_signed_in();

        let mut message = String::from("Rayu Auth Status\n\n");
        message.push_str(&format!(
            "  - {}\n",
            rayu_snapshot_identity_line(&snapshot)
        ));
        if snapshot.oauth_shadows_api_key {
            message.push_str(
                "  - Note: a separate RAYU_API_KEY is also present and ignored while RayuCode Auth is active (run /logout to clear local credentials)\n",
            );
        } else if snapshot.env_overrides_saved_key {
            message.push_str(
                "  - Warning: shell $RAYU_API_KEY overrides the saved key in rayu.env\n",
            );
        }
        message.push_str(&format!("  - Gateway: {}\n", crate::rayu::gateway_base()));
        message.push_str(&format!("  - Account: {}\n", crate::rayu::account_url()));

        // The picker's Rayu rows come from the daemon's synced route catalog in
        // remote mode and from the in-process provider in local mode.
        let catalog_count = self.rayu_live_catalog_route_count();
        message.push_str(&format!(
            "  - Catalog: {} hosted model(s) in the live catalog\n",
            catalog_count
        ));

        if has_credentials {
            message.push_str(
                "\nFetching live credits… (Use /logout to sign out or switch between RayuCode Auth and a Rayu API key.)",
            );
        } else {
            message.push_str("\nSigned out. Run /logout to open the Rayu sign-in screen.");
        }

        self.push_display_message(DisplayMessage::system(message));

        if !has_credentials {
            return;
        }
        let session_id = self
            .active_client_session_id()
            .map(ToString::to_string)
            .unwrap_or_else(|| self.session.id.clone());
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let publish = |message: String, status: &'static str| {
                crate::bus::Bus::global().publish(crate::bus::BusEvent::UiActivity(
                    crate::bus::UiActivity::background(Some(session_id.clone()), message, Some(status)),
                ));
            };
            let Some(credential) = crate::rayu::gateway_credential().await else {
                publish(
                    "Rayu Auth Status\n\nNo usable credential. Run /logout to sign in again."
                        .to_string(),
                    "Rayu auth status unavailable",
                );
                return;
            };
            match crate::rayu::fetch_credits(&credential).await {
                Ok(credits) => {
                    let mut body = String::from("Rayu Credits\n\n");
                    for line in rayu_credits_status_lines(&credits) {
                        body.push_str(&format!("  - {line}\n"));
                    }
                    publish(body, "Rayu credits loaded");
                }
                Err(error) => publish(
                    format!(
                        "Rayu Auth Status\n\nCould not load live credits: {error}\n\nThe local credential was retained. Retry /auth, run /auth doctor, or use /logout."
                    ),
                    "Rayu auth status unavailable",
                ),
            }
        });
    }

    pub(super) fn rayu_live_catalog_route_count(&self) -> usize {
        let count_rayu = |routes: &[crate::provider::ModelRoute]| {
            routes
                .iter()
                .filter(|route| {
                    route
                        .api_method
                        .eq_ignore_ascii_case(crate::rayu::RAYU_ROUTE_API_METHOD)
                })
                .count()
        };
        if self.is_remote {
            count_rayu(&self.remote_model_options)
        } else {
            count_rayu(&self.provider.model_routes())
        }
    }
}

fn rayu_snapshot_identity_line(snapshot: &crate::rayu::RayuAuthSnapshot) -> String {
    match &snapshot.active {
        crate::rayu::ActiveRayuCredential::OAuth {
            email,
            display_name,
            ..
        } => {
            let name = display_name.as_deref().filter(|s| !s.trim().is_empty());
            let email = email.as_deref().filter(|s| !s.trim().is_empty());
            match (name, email) {
                (Some(name), Some(email)) => format!("Signed in: {name} <{email}>"),
                (Some(name), None) => format!("Signed in: {name}"),
                (None, Some(email)) => format!("Signed in: {email}"),
                (None, None) => "Signed in: browser account".to_string(),
            }
        }
        crate::rayu::ActiveRayuCredential::ApiKey {
            source,
            masked_preview,
            ..
        } => format!(
            "Credential: {} API key ({masked_preview} · {})",
            crate::rayu::RAYU_API_KEY_ENV,
            source.label()
        ),
        crate::rayu::ActiveRayuCredential::SignedOut => "Credentials: signed out".to_string(),
    }
}

/// One-line identity for the status header: the signed-in user when a session
/// exists, otherwise the configured API key, otherwise a login hint.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn rayu_identity_line(
    session: Option<&crate::rayu::RayuSession>,
    has_api_key: bool,
) -> String {
    if let Some(session) = session {
        let user = &session.user;
        let name = user
            .display_name
            .as_deref()
            .filter(|name| !name.trim().is_empty());
        let email = user
            .email
            .as_deref()
            .filter(|email| !email.trim().is_empty());
        return match (name, email) {
            (Some(name), Some(email)) => format!("Signed in: {name} <{email}>"),
            (Some(name), None) => format!("Signed in: {name}"),
            (None, Some(email)) => format!("Signed in: {email}"),
            (None, None) => format!("Signed in: user {}", user.id),
        };
    }
    if has_api_key {
        return format!("Credential: {} API key", crate::rayu::RAYU_API_KEY_ENV);
    }
    "Credentials: not configured".to_string()
}

/// Pure render of the gateway credits payload so the wording is unit-testable
/// without a network or an App.
pub(super) fn rayu_credits_status_lines(credits: &crate::rayu::RayuCredits) -> Vec<String> {
    let mut lines = Vec::new();
    let plan = credits.display_plan_name();
    lines.push(format!("Plan: {plan}"));
    if credits.is_team_scope() {
        if let Some(team) = &credits.team {
            let role = team.role.trim();
            if !role.is_empty() {
                lines.push(format!("Scope: team ({role})"));
            } else {
                lines.push("Scope: team".to_string());
            }
        } else {
            lines.push("Scope: team".to_string());
        }
    }
    let used_period = credits.used_credits.max(0.0);
    match credits
        .credits_per_period
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        Some(per_period) => {
            lines.push(format!(
                "Credits: {used_period:.2} of {per_period:.2} used this period"
            ));
        }
        None => lines.push(format!("Credits used this period: {used_period:.2}")),
    }
    if let Some(remaining) = credits.remaining_credits.filter(|value| value.is_finite()) {
        lines.push(format!("Remaining: {remaining:.2} credits"));
    }
    if let Some(team) = &credits.team {
        if team.bucket_quota.is_finite() && team.bucket_quota > 0.0 {
            lines.push(format!(
                "Team seat remaining: {:.2} of {:.2} credits",
                team.bucket_remaining.max(0.0),
                team.bucket_quota
            ));
        }
        if team.purchased_remaining.is_finite() && team.purchased_remaining > 0.0 {
            lines.push(format!(
                "Team extra credits: {:.2} remaining",
                team.purchased_remaining
            ));
        }
    }
    if credits.topup_balance.is_finite() && credits.topup_balance > 0.0 {
        lines.push(format!(
            "Top-up balance: {:.2} credits",
            credits.topup_balance
        ));
    }
    if credits.reset_seconds > 0 {
        lines.push(format!(
            "Resets in: {}",
            format_reset_countdown(credits.reset_seconds)
        ));
    } else if let Some(end) = credits.period_end.as_deref() {
        lines.push(format!("Period ends: {end}"));
    }
    if credits.is_pacing_enforced() {
        if let Some(cap) = credits.credits_per_5h.filter(|v| v.is_finite() && *v > 0.0) {
            let used = credits.window_used_credits.max(0.0);
            let reset = if credits.window_reset_seconds > 0 {
                format!(
                    " (resets in {})",
                    format_reset_countdown(credits.window_reset_seconds)
                )
            } else {
                String::new()
            };
            lines.push(format!("Session window: {used:.2} / {cap:.2} used{reset}"));
        }
        if let Some(cap) = credits
            .credits_per_week
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            let used = credits.week_used_credits.max(0.0);
            let reset = if credits.week_reset_seconds > 0 {
                format!(
                    " (resets in {})",
                    format_reset_countdown(credits.week_reset_seconds)
                )
            } else {
                String::new()
            };
            lines.push(format!("Weekly window: {used:.2} / {cap:.2} used{reset}"));
        }
    }
    if let Some(max_turns) = credits.max_daily_turns.filter(|&v| v > 0) {
        let used = credits.turns_used_today.max(0);
        let reset = if credits.turns_reset_seconds > 0 {
            format!(
                " (resets in {})",
                format_reset_countdown(credits.turns_reset_seconds)
            )
        } else {
            String::new()
        };
        lines.push(format!("Daily turns: {used} / {max_turns} used{reset}"));
    }
    if let Some(mode) = credits
        .limit_mode
        .as_deref()
        .filter(|mode| !mode.is_empty())
    {
        lines.push(format!("Limit mode: {mode}"));
    }
    if let Some(key) = &credits.api_key {
        match key.credit_limit {
            Some(limit) => lines.push(format!("API key limit: {limit:.2} credits per period")),
            None => lines.push("API key limit: uncapped".to_string()),
        }
        if !key.allowed_models.is_empty() {
            lines.push(format!("API key models: {}", key.allowed_models.join(", ")));
        }
        if let Some(rpm) = key.rate_limit_rpm.filter(|rpm| *rpm > 0) {
            lines.push(format!("API key rate limit: {rpm} requests/min"));
        }
    }
    lines
}

fn format_reset_countdown(seconds: i64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

#[cfg(test)]
#[path = "auth_rayu_status_tests.rs"]
mod tests;
