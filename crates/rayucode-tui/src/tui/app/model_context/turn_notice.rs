use super::*;

impl App {
    /// Format a structured [`crate::protocol::TurnNotice`] into a clean TUI
    /// message: warm amber `"notice"` for usage/pacing/rate/plan limits (never
    /// red `"Error:"`), or red `"error"` with `request_id:` on its own dimmed line
    /// for genuine errors.
    pub(in crate::tui::app) fn display_message_for_turn_notice(
        notice: &crate::protocol::TurnNotice,
    ) -> DisplayMessage {
        if notice.severity == crate::protocol::TurnNoticeSeverity::Limit {
            let mut header = notice.title.clone();
            if let Some(secs) = notice.reset_seconds.filter(|&s| s > 0) {
                let eta = crate::rayu::format_reset_eta(secs as i64);
                let label = if notice.transient {
                    format!("Retry {eta}")
                } else if notice.reason.as_deref() == Some("period_limit") {
                    format!("Renews {eta}")
                } else {
                    format!("Resets {eta}")
                };
                header = format!("{header} · {label}");
            }
            let mut lines = vec![notice.message.clone()];
            let hint = match notice.category.as_str() {
                "pacing_limit" if notice.scope.as_deref() == Some("team") => notice
                    .action_url
                    .as_deref()
                    .map(|u| format!("Ask a team admin to adjust pacing at {u}")),
                "pacing_limit" => Some(format!(
                    "Run /usage to inspect windows, or turn on \"Use all credits\" at {}",
                    notice
                        .action_url
                        .as_deref()
                        .unwrap_or("https://rayucode.com/dashboard/plan")
                )),
                "credit_limit" => Some(
                    match (
                        notice.action_url.as_deref(),
                        notice.secondary_url.as_deref(),
                    ) {
                        (Some(plan), Some(credits)) => {
                            format!("Upgrade at {plan} or add credits at {credits}")
                        }
                        (Some(plan), None) => format!("Upgrade at {plan}"),
                        _ => "Run /usage to inspect your balance.".to_string(),
                    },
                ),
                "daily_limit" => Some(format!(
                    "Upgrade at {}",
                    notice
                        .action_url
                        .as_deref()
                        .unwrap_or("https://rayucode.com/dashboard/plan")
                )),
                "team_limit" => notice.action_url.as_deref().map(|u| {
                    if notice.reason.as_deref() == Some("team_plan_required") {
                        format!("Purchase a team plan at {u}")
                    } else {
                        format!("Ask a team admin to add credits at {u}")
                    }
                }),
                "api_key_limit" => notice
                    .action_url
                    .as_deref()
                    .map(|u| format!("Update key limits at {u}")),
                "provider_limit" => {
                    Some("Wait a moment and retry, or run /model to switch models.".to_string())
                }
                "plan_access" => notice
                    .action_url
                    .as_deref()
                    .map(|u| format!("Run /model to pick another model, or manage access at {u}")),
                "model_access" => notice.action_url.as_deref().map(ToString::to_string),
                _ => notice.action_url.as_deref().map(ToString::to_string),
            };
            if let Some(hint) = hint
                && !lines[0].contains(&hint)
            {
                lines.push(hint);
            }
            return DisplayMessage::notice(Some(header), lines.join("\n"));
        }

        let mut lines = vec![format!("{}: {}", notice.title, notice.message)];
        if let Some(url) = notice.action_url.as_deref().filter(|u| !u.is_empty())
            && !lines[0].contains(url)
        {
            lines.push(url.to_string());
        }
        if let Some(req_id) = notice.request_id.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!("request_id: {req_id}"));
        }
        DisplayMessage::error(lines.join("\n"))
    }

    pub(in crate::tui::app) fn handle_turn_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        let notice = crate::rayu::extract_turn_notice_from_text(&error);
        self.handle_turn_error_with_notice(error, notice);
    }

    pub(in crate::tui::app) fn handle_turn_error_with_notice(
        &mut self,
        error: String,
        notice: Option<crate::protocol::TurnNotice>,
    ) {
        self.refresh_openai_usage_after_quota_error(&error);
        self.last_stream_error = Some(error.clone());
        self.last_turn_was_limit = notice
            .as_ref()
            .is_some_and(|n| n.severity == crate::protocol::TurnNoticeSeverity::Limit);

        if let Some(prompt) = crate::provider::parse_failover_prompt_message(&error) {
            self.handle_provider_failover_prompt(prompt);
            self.restore_failed_input_to_box();
            return;
        }
        self.restore_failed_input_to_box();

        let visible_error = Self::compact_provider_failure(&error);
        if self.maybe_open_model_access_dialog_from_error(&error) {
            if let Some(notice) = notice.as_ref() {
                self.push_display_message(Self::display_message_for_turn_notice(notice));
            } else {
                self.push_display_message(DisplayMessage::notice(
                    Some("Model access required".to_string()),
                    visible_error,
                ));
            }
            self.set_status_notice("Model access action required");
            return;
        }
        if is_request_payload_too_large_error(&error) {
            // 413 is a request body-size rejection driven by inline images.
            // Strip oversized images now so a manual resubmit (or auto-poke
            // retry) goes through, and keep auto-poke alive.
            let stripped = self
                .session
                .strip_oversized_images_adaptively(crate::compaction::PAYLOAD_IMAGE_CHAR_BUDGET);
            if stripped > 0 {
                self.messages.clear();
                self.reseed_compaction_from_provider_messages();
                self.push_display_message(DisplayMessage::error(format!(
                    "Error: {} Dropped {} oversized image(s); you can retry.",
                    visible_error, stripped
                )));
            } else {
                self.push_display_message(DisplayMessage::error(format!(
                    "Error: {} Request body was too large but no inline images could be dropped. Run /fix to try manual recovery.",
                    visible_error
                )));
                super::commands::stop_auto_poke_for_non_retryable_error(self, &error);
                self.stop_overnight_auto_poke_for_non_retryable_error(&error);
            }
            return;
        }

        if is_context_limit_error(&error) {
            let recovery = self.auto_recover_context_limit();
            let should_stop_auto_poke = recovery.is_none();
            let hint = match recovery {
                Some(msg) => format!(" {}", msg),
                None => " Context limit exceeded but auto-recovery failed. Run /fix to try manual recovery.".to_string(),
            };
            self.push_display_message(DisplayMessage::error(format!(
                "Error: {}{}",
                visible_error, hint
            )));
            if should_stop_auto_poke {
                super::commands::stop_auto_poke_for_non_retryable_error(self, &error);
                self.stop_overnight_auto_poke_for_non_retryable_error(&error);
            }
            return;
        }

        if let Some(notice) = notice.as_ref() {
            let is_non_failover_limit = notice.severity
                == crate::protocol::TurnNoticeSeverity::Limit
                && matches!(
                    notice.category.as_str(),
                    "pacing_limit"
                        | "credit_limit"
                        | "daily_limit"
                        | "team_limit"
                        | "api_key_limit"
                        | "plan_access"
                        | "model_access"
                );
            if is_non_failover_limit {
                self.push_display_message(Self::display_message_for_turn_notice(notice));
                self.set_status_notice(notice.title.clone());
                super::commands::stop_auto_poke_for_non_retryable_error(self, &error);
                self.stop_overnight_auto_poke_for_non_retryable_error(&error);
                return;
            }
            let offered = self.offer_fallback_after_error(&error);
            if offered && self.pending_provider_failover.is_some() {
                // The countdown notice already includes the compact cause.
            } else {
                self.push_display_message(Self::display_message_for_turn_notice(notice));
                if notice.severity == crate::protocol::TurnNoticeSeverity::Limit {
                    self.set_status_notice(notice.title.clone());
                }
            }
            super::commands::stop_auto_poke_for_non_retryable_error(self, &error);
            self.stop_overnight_auto_poke_for_non_retryable_error(&error);
            return;
        }

        // Offer a one-keypress switch to the next best model/auth-method
        // (e.g. broken API key -> working OAuth login) before giving up. The
        // offer is informational; auto-poke still stops so an unattended loop
        // does not silently keep retrying a path that needs a human decision.
        let offered = self.offer_fallback_after_error(&error);
        if offered && self.pending_provider_failover.is_some() {
            // The countdown notice already includes the compact cause.
        } else if offered || crate::rayu::is_self_contained_rayu_guidance(&error) {
            self.push_display_message(DisplayMessage::error(format!("Error: {}", visible_error)));
        } else {
            self.push_display_message(DisplayMessage::error(format!(
                "Error: {} Run /fix to attempt recovery.",
                visible_error
            )));
        }
        super::commands::stop_auto_poke_for_non_retryable_error(self, &error);
        self.stop_overnight_auto_poke_for_non_retryable_error(&error);
    }
}
