use super::*;

pub(crate) fn render_auth_doctor_markdown(provider_filter: Option<&str>) -> String {
    let status = crate::auth::AuthStatus::check();
    let validation = crate::auth::validation::load_all();
    let providers = match provider_filter {
        Some(provider_id) => match resolve_account_provider_descriptor(provider_id) {
            Some(provider) => vec![provider],
            None => {
                if !crate::rayu::other_providers_enabled()
                    && (crate::provider_catalog::is_known_other_provider_id(provider_id)
                        || provider_id.eq_ignore_ascii_case("openai-compatible"))
                {
                    return crate::rayu::other_providers_disabled_message().to_string();
                }
                return format!(
                    "Unknown provider {}. Use /auth doctor with a valid provider id.",
                    provider_id
                );
            }
        },
        None => {
            let configured = crate::provider_catalog::auth_status_login_providers()
                .into_iter()
                .filter(|provider| status.assessment_for_provider(*provider).is_configured())
                .collect::<Vec<_>>();
            if configured.is_empty() {
                crate::provider_catalog::auth_status_login_providers().to_vec()
            } else {
                configured
            }
        }
    };

    let mut sections = Vec::new();
    for provider in providers {
        let assessment = status.assessment_for_provider(provider);
        let validation_label = validation
            .get(provider.id)
            .map(crate::auth::validation::format_record_label);
        let recommended_actions =
            crate::auth::doctor::recommended_actions(provider, &assessment, None);
        let diagnostics = crate::auth::doctor::diagnostics(provider, &assessment, None);
        let needs_attention = crate::auth::doctor::needs_attention(&assessment, None);

        let mut lines = vec![format!("{} ({})", provider.display_name, provider.id)];
        lines.push(format!(
            "  - Status: {}",
            match assessment.state {
                crate::auth::AuthState::Available => "ready",
                crate::auth::AuthState::Expired => "needs attention",
                crate::auth::AuthState::NotConfigured => "setup needed",
            }
        ));
        lines.push(format!("  - Method: {}", assessment.method_detail));
        lines.push(format!("  - Health: {}", assessment.health_summary()));
        lines.push(format!(
            "  - Credential source: {} ({})",
            assessment.credential_source.label(),
            assessment.credential_source_detail
        ));
        lines.push(format!(
            "  - Refresh: {}",
            assessment.refresh_support.label()
        ));
        lines.push(format!(
            "  - Validation method: {}",
            assessment.validation_method.label()
        ));
        lines.push(format!(
            "  - Last refresh: {}",
            assessment
                .last_refresh
                .as_ref()
                .map(crate::auth::refresh_state::format_record_label)
                .as_deref()
                .unwrap_or("not recorded")
        ));
        lines.push(format!(
            "  - Validation: {}",
            validation_label.as_deref().unwrap_or("not validated")
        ));
        lines.push(format!(
            "  - Needs attention: {}",
            if needs_attention { "yes" } else { "no" }
        ));
        if !diagnostics.is_empty() {
            lines.push(String::new());
            lines.push("Diagnostics".to_string());
            for diagnostic in diagnostics {
                lines.push(format!("  - {}", diagnostic));
            }
        }
        if !recommended_actions.is_empty() {
            lines.push(String::new());
            lines.push("Next steps".to_string());
            for action in recommended_actions {
                lines.push(format!("  - {}", action));
            }
        }
        sections.push(lines.join("\n"));
    }

    sections.join("\n\n")
}
