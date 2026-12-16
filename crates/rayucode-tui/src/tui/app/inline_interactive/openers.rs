use super::helpers::{
    agent_model_default_summary, agent_model_target_config_path, agent_model_target_label,
    agent_model_target_slug, format_subagent_decision_short, load_agent_model_override,
    model_entry_base_name, model_entry_saved_spec, resolve_tui_subagent_model_decision,
    tui_coordinator_identity,
};
use super::*;
use crate::tui::{
    AgentModelTarget, InlineInteractiveState, PickerAction, PickerEntry, PickerKind, PickerOption,
};

impl App {
    pub(crate) fn open_agents_picker(&mut self) {
        if crate::tui::app::commands_dispatch::ssh_local_action_blocked(
            self,
            "Agent model configuration",
        ) {
            return;
        }
        let models = [
            AgentModelTarget::Swarm,
            AgentModelTarget::Review,
            AgentModelTarget::Judge,
            AgentModelTarget::Memory,
            AgentModelTarget::Ambient,
        ]
        .into_iter()
        .map(|target| {
            let configured = if self.agent_models_global_scope {
                load_agent_model_override(target)
            } else {
                self.session.effective_agent_model_for(
                    &self.agent_models_session_id(),
                    agent_model_target_slug(target),
                    load_agent_model_override(target),
                )
            };
            let (summary, swarm_conflict) = if target == AgentModelTarget::Swarm {
                let (decision, conflict) =
                    resolve_tui_subagent_model_decision(self, self.agent_models_global_scope, false);
                let summary = match decision {
                    Ok(decision) => format_subagent_decision_short(&decision),
                    Err(error) => format!("invalid ({error})"),
                };
                (summary, conflict)
            } else {
                let summary = configured
                    .clone()
                    .unwrap_or_else(|| agent_model_default_summary(target, self));
                (summary, None)
            };
            PickerEntry {
                name: format!(
                    "{} [{}]",
                    agent_model_target_label(target),
                    if self.agent_models_global_scope {
                        "global"
                    } else {
                        "session"
                    }
                ),
                options: vec![PickerOption {
                    provider: summary,
                    api_method: agent_model_target_config_path(target).to_string(),
                    available: true,
                    presentation: None,
                    detail: if target == AgentModelTarget::Swarm {
                        if let Some(conflict) = swarm_conflict {
                            format!(
                                "/subagent-model · conflict: {} vs legacy {} · routing: /swarm-prompt",
                                conflict.canonical, conflict.legacy
                            )
                        } else {
                            "/subagent-model · routing: /swarm-prompt".to_string()
                        }
                    } else if target == AgentModelTarget::Memory {
                        "/agent memory · extraction only, recall uses Jev".to_string()
                    } else {
                        format!("/agent {}", agent_model_target_slug(target))
                    },
                    estimated_reference_cost_micros: None,
                    access: None,
                }],
                action: PickerAction::AgentTarget(target),
                selected_option: 0,
                is_current: false,
                is_default: configured.is_some(),
                is_favorite: false,
                recommended: false,
                recommendation_rank: usize::MAX,
                usage_score: 0,
                old: false,
                created_date: None,
                effort: None,
            }
        })
        .collect();

        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Model,
            filtered: (0..5).collect(),
            entries: models,
            selected: 0,
            column: 0,
            filter: String::new(),
            preview: false,
        });
        self.input.clear();
        self.cursor_pos = 0;
    }

    pub(crate) fn open_login_picker_inline(&mut self) {
        self.open_auth_provider_picker_inline(false);
    }

    pub(crate) fn open_logout_picker_inline(&mut self) {
        self.open_auth_provider_picker_inline(true);
    }

    fn open_auth_provider_picker_inline(&mut self, logout: bool) {
        if crate::tui::app::commands_dispatch::ssh_local_action_blocked(
            self,
            "Local authentication",
        ) {
            return;
        }
        let status = crate::auth::AuthStatus::check_fast();
        let rayu_only_picker = !crate::rayu::other_providers_enabled()
            || (!logout && super::super::onboarding_flow::rayu_auth_gate_active_in_tui());
        let providers = if rayu_only_picker {
            vec![crate::provider_catalog::RAYU_LOGIN_PROVIDER]
        } else {
            crate::provider_catalog::tui_login_providers()
        };
        let has_rayu_session = crate::rayu::has_usable_session();
        let has_rayu_key = crate::rayu::has_api_key();
        let has_saved_rayu_key = crate::rayu::has_saved_api_key();
        let mut models = providers
            .into_iter()
            .filter(|provider| {
                // Logging out of the auto-import descriptor is meaningless: there is
                // no saved session for it, only detected external logins.
                !(logout
                    && matches!(
                        provider.target,
                        crate::provider_catalog::LoginProviderTarget::AutoImport
                    ))
            })
            .map(|provider| {
                if rayu_only_picker
                    && matches!(
                        provider.target,
                        crate::provider_catalog::LoginProviderTarget::Rayu
                    )
                {
                    return if logout {
                        let any_rayu = has_rayu_session || has_rayu_key;
                        PickerEntry {
                            name: provider.display_name.to_string(),
                            options: vec![PickerOption {
                                provider: "OAuth + API key".to_string(),
                                api_method: if any_rayu { "logout" } else { "signed out" }
                                    .to_string(),
                                available: true,
                                presentation: None,
                                detail: "Clear Rayu account session, saved API key, and cached catalogs"
                                    .to_string(),
                                estimated_reference_cost_micros: None,
                                access: None,
                            }],
                            action: PickerAction::Logout(provider),
                            selected_option: 0,
                            is_current: any_rayu,
                            is_default: false,
                            is_favorite: false,
                            recommended: false,
                            recommendation_rank: usize::MAX,
                            usage_score: 0,
                            old: false,
                            created_date: None,
                            effort: None,
                        }
                    } else {
                        PickerEntry {
                            name: provider.display_name.to_string(),
                            options: vec![PickerOption {
                                provider: "OAuth".to_string(),
                                api_method: if has_rayu_session { "active" } else { "setup" }
                                    .to_string(),
                                available: true,
                                presentation: None,
                                detail: if has_rayu_session {
                                    format!(
                                        "Rayu account session (`{}`) · Sign in or switch Rayu account in browser",
                                        crate::rayu::session_path_display()
                                    )
                                } else {
                                    "Sign in with your Rayu account in the browser".to_string()
                                },
                                estimated_reference_cost_micros: None,
                                access: None,
                            }],
                            action: PickerAction::Login(provider),
                            selected_option: 0,
                            is_current: has_rayu_session,
                            is_default: false,
                            is_favorite: false,
                            recommended: provider.recommended,
                            recommendation_rank: usize::MAX,
                            usage_score: 0,
                            old: false,
                            created_date: None,
                            effort: None,
                        }
                    };
                }
                let assessment = status.assessment_for_provider(provider);
                let auth_state = assessment.state;
                let state_label = match auth_state {
                    crate::auth::AuthState::Available => {
                        if matches!(
                            provider.target,
                            crate::provider_catalog::LoginProviderTarget::AutoImport
                        ) {
                            "detected"
                        } else {
                            "configured"
                        }
                    }
                    crate::auth::AuthState::Expired => "attention",
                    crate::auth::AuthState::NotConfigured => "setup",
                };
                PickerEntry {
                    name: provider.display_name.to_string(),
                    options: vec![PickerOption {
                        provider: provider.auth_kind.label().to_string(),
                        api_method: state_label.to_string(),
                        available: true,
                        presentation: None,
                        detail: format!("{} · {}", assessment.method_detail, provider.menu_detail),
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: if logout {
                        PickerAction::Logout(provider)
                    } else {
                        PickerAction::Login(provider)
                    },
                    selected_option: 0,
                    is_current: auth_state == crate::auth::AuthState::Available,
                    is_default: false,
                    is_favorite: false,
                    recommended: provider.recommended,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                }
            })
            .collect::<Vec<_>>();

        if !logout {
            if !rayu_only_picker {
                let mut saved_accounts =
                    super::super::auth_account_picker_saved_accounts::saved_login_picker_entries(
                        self.provider.name(),
                        self.provider.oauth_account_label().as_deref(),
                    );
                saved_accounts.extend(models);
                models = saved_accounts;
            } else {
                models.push(PickerEntry {
                    name: "Rayu API Key".to_string(),
                    options: vec![PickerOption {
                        provider: "API key".to_string(),
                        api_method: if has_rayu_key && !has_rayu_session {
                            "active"
                        } else if has_rayu_key {
                            "configured"
                        } else {
                            "setup"
                        }
                        .to_string(),
                        available: true,
                        presentation: None,
                        detail: "rayu-api · Enter or replace RAYU_API_KEY (rayu_sk_live_…)"
                            .to_string(),
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: PickerAction::LoginRayuApiKey,
                    selected_option: 0,
                    is_current: has_rayu_key && !has_rayu_session,
                    is_default: false,
                    is_favorite: false,
                    recommended: false,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                });
            }
        } else if rayu_only_picker {
            models.push(PickerEntry {
                name: "Rayu API Key".to_string(),
                options: vec![PickerOption {
                    provider: "API key".to_string(),
                    api_method: if has_saved_rayu_key {
                        "logout"
                    } else {
                        "not saved"
                    }
                    .to_string(),
                    available: true,
                    presentation: None,
                    detail: "rayu-api · Clear saved RAYU_API_KEY from rayu.env".to_string(),
                    estimated_reference_cost_micros: None,
                    access: None,
                }],
                action: PickerAction::LogoutRayuApiKey,
                selected_option: 0,
                is_current: has_rayu_key && !has_rayu_session,
                is_default: false,
                is_favorite: false,
                recommended: false,
                recommendation_rank: usize::MAX,
                usage_score: 0,
                old: false,
                created_date: None,
                effort: None,
            });
        }

        if logout && crate::rayu::other_providers_enabled() {
            // Prepend a synthetic "All providers" entry that logs out everywhere.
            models.insert(
                0,
                PickerEntry {
                    name: "All providers".to_string(),
                    options: vec![PickerOption {
                        provider: "all".to_string(),
                        api_method: "logout".to_string(),
                        available: true,
                        presentation: None,
                        detail: "Log out of every provider with a saved session".to_string(),
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: PickerAction::LogoutAll,
                    selected_option: 0,
                    is_current: false,
                    is_default: false,
                    is_favorite: false,
                    recommended: false,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                },
            );
        }

        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Login,
            filtered: (0..models.len()).collect(),
            entries: models,
            selected: 0,
            column: 0,
            filter: String::new(),
            preview: false,
        });
        self.input.clear();
        self.cursor_pos = 0;
    }

    pub(crate) fn open_agent_model_picker(&mut self, target: AgentModelTarget) {
        if crate::tui::app::commands_dispatch::ssh_local_action_blocked(
            self,
            "Agent model configuration",
        ) {
            return;
        }
        self.open_model_picker();
        let load_started = std::time::Instant::now();
        while self.pending_model_picker_load.is_some()
            && load_started.elapsed() < std::time::Duration::from_secs(2)
        {
            if self.poll_model_picker_load() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        if let Some(mut picker) = self.inline_interactive_state.take() {
            self.configure_agent_model_picker(&mut picker, target);
            self.inline_interactive_state = Some(picker);
        }
    }

    pub(super) fn configure_agent_model_picker(
        &self,
        picker: &mut InlineInteractiveState,
        target: AgentModelTarget,
    ) {
        let global_scope = self.agent_models_global_scope;
        let session_id = self.agent_models_session_id();
        let configured = if global_scope {
            load_agent_model_override(target)
        } else {
            let canonical = self
                .session
                .raw_agent_model_override_for(&session_id, agent_model_target_slug(target));
            if target == AgentModelTarget::Swarm {
                canonical.or_else(|| {
                    (!crate::session::Session::swarm_override_is_synced(&session_id))
                        .then(|| {
                            self.session
                                .subagent_model
                                .clone()
                                .map(|m| m.trim().to_string())
                                .filter(|m| !m.is_empty())
                        })
                        .flatten()
                })
            } else {
                canonical
            }
        };

        // Strip any prior synthetic rows so re-configuring on preview typing or
        // async catalog refresh stays idempotent.
        picker.entries.retain(|entry| {
            let synthetic_option = entry.options.first().is_some_and(|option| {
                matches!(
                    option.provider.as_str(),
                    "default" | "inherit" | "saved override"
                ) || option.api_method == "agent_profile"
            });
            !matches!(
                entry.action,
                PickerAction::AgentModelChoice {
                    clear_override: true,
                    ..
                } | PickerAction::SubagentModelChoice { .. }
            ) && !synthetic_option
        });

        if target == AgentModelTarget::Memory && crate::rayu::other_providers_enabled() {
            picker.entries.retain(|entry| {
                matches!(
                    crate::provider::provider_for_model(&model_entry_base_name(entry)),
                    Some("openai" | "claude")
                )
            });
        }

        for entry in &mut picker.entries {
            let matches_saved = configured.as_deref().map(|saved| {
                let base = model_entry_base_name(entry);
                model_entry_saved_spec(entry) == saved || base == saved
            }) == Some(true);
            entry.action = PickerAction::AgentModelChoice {
                target,
                clear_override: false,
            };
            entry.is_current = matches_saved;
            entry.is_default = false;
        }

        if target == AgentModelTarget::Swarm {
            // Optional configured agent profiles are selectable directly from
            // the shared picker (saved as `profile:<name>`).
            let profiles = if global_scope {
                crate::config::Config::load().agents.profiles
            } else {
                crate::session::effective_agent_profiles_for(&session_id)
            };
            let mut profile_entries = Vec::new();
            for profile in profiles {
                let spec = format!("profile:{}", profile.name);
                let is_current = configured.as_deref().is_some_and(|saved| {
                    saved.eq_ignore_ascii_case(&spec) || saved.eq_ignore_ascii_case(&profile.name)
                });
                let provider_desc = match profile.effort.as_deref() {
                    Some(effort) if !effort.trim().is_empty() => {
                        format!("{} ({effort})", profile.model)
                    }
                    _ => profile.model.clone(),
                };
                profile_entries.push(PickerEntry {
                    name: spec,
                    options: vec![PickerOption {
                        provider: provider_desc,
                        api_method: "agent_profile".to_string(),
                        available: true,
                        presentation: None,
                        detail: if profile.description.trim().is_empty() {
                            "agent profile".to_string()
                        } else {
                            profile.description
                        },
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: PickerAction::AgentModelChoice {
                        target,
                        clear_override: false,
                    },
                    selected_option: 0,
                    is_current,
                    is_default: false,
                    is_favorite: false,
                    recommended: false,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                });
            }
            for (idx, profile_entry) in profile_entries.into_iter().enumerate() {
                picker.entries.insert(idx, profile_entry);
            }
        }

        let is_inherit_saved = configured
            .as_deref()
            .is_some_and(crate::server::is_inherit_sentinel);
        if let Some(saved) = configured.as_deref()
            && !is_inherit_saved
        {
            let already_present = picker.entries.iter().any(|entry| {
                entry.is_current
                    || model_entry_saved_spec(entry) == saved
                    || model_entry_base_name(entry) == saved
            });
            if !already_present {
                picker.entries.insert(
                    0,
                    PickerEntry {
                        name: saved.to_string(),
                        options: vec![PickerOption {
                            provider: "saved override".to_string(),
                            api_method: agent_model_target_config_path(target).to_string(),
                            available: true,
                            presentation: None,
                            detail: "not in current picker catalog".to_string(),
                            estimated_reference_cost_micros: None,
                            access: None,
                        }],
                        action: PickerAction::AgentModelChoice {
                            target,
                            clear_override: false,
                        },
                        selected_option: 0,
                        is_current: true,
                        is_default: false,
                        is_favorite: false,
                        recommended: false,
                        recommendation_rank: usize::MAX,
                        usage_score: 0,
                        old: false,
                        created_date: None,
                        effort: None,
                    },
                );
            }
        }

        if target == AgentModelTarget::Swarm {
            let (default_decision, _) =
                resolve_tui_subagent_model_decision(self, global_scope, true);
            let (_, conflict) = resolve_tui_subagent_model_decision(self, global_scope, false);
            let default_resolved = match default_decision {
                Ok(decision) => format_subagent_decision_short(&decision),
                Err(error) => format!("invalid ({error})"),
            };
            let coordinator_label = tui_coordinator_identity(self)
                .model
                .unwrap_or_else(|| "current main model".to_string());
            let mut default_detail = if global_scope {
                format!("clear global pin → {default_resolved}")
            } else {
                format!("clear session choice → {default_resolved}")
            };
            if let Some(conflict) = conflict
                && !global_scope
            {
                default_detail.push_str(&format!(
                    " · overrides legacy {}",
                    conflict.legacy
                ));
            }
            picker.entries.insert(
                0,
                PickerEntry {
                    name: "Use default".to_string(),
                    options: vec![PickerOption {
                        provider: "default".to_string(),
                        api_method: agent_model_target_config_path(target).to_string(),
                        available: true,
                        presentation: None,
                        detail: default_detail,
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: PickerAction::AgentModelChoice {
                        target,
                        clear_override: true,
                    },
                    selected_option: 0,
                    is_current: configured.is_none(),
                    is_default: false,
                    is_favorite: false,
                    recommended: false,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                },
            );
            picker.entries.insert(
                1,
                PickerEntry {
                    name: "Inherit main model".to_string(),
                    options: vec![PickerOption {
                        provider: "inherit".to_string(),
                        api_method: agent_model_target_config_path(target).to_string(),
                        available: true,
                        presentation: None,
                        detail: format!("always inherit main model ({coordinator_label})"),
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: PickerAction::AgentModelChoice {
                        target,
                        clear_override: false,
                    },
                    selected_option: 0,
                    is_current: is_inherit_saved,
                    is_default: false,
                    is_favorite: false,
                    recommended: false,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                },
            );
        } else {
            let inherit_summary = agent_model_default_summary(target, self);
            picker.entries.insert(
                0,
                PickerEntry {
                    name: if global_scope {
                        format!("use global fallback ({})", inherit_summary)
                    } else {
                        "use global default [session]".to_string()
                    },
                    options: vec![PickerOption {
                        provider: "default".to_string(),
                        api_method: agent_model_target_config_path(target).to_string(),
                        available: true,
                        presentation: None,
                        detail: if global_scope {
                            "clear global default".to_string()
                        } else {
                            format!("clear only this session override · {}", inherit_summary)
                        },
                        estimated_reference_cost_micros: None,
                        access: None,
                    }],
                    action: PickerAction::AgentModelChoice {
                        target,
                        clear_override: true,
                    },
                    selected_option: 0,
                    is_current: configured.is_none(),
                    is_default: false,
                    is_favorite: false,
                    recommended: false,
                    recommendation_rank: usize::MAX,
                    usage_score: 0,
                    old: false,
                    created_date: None,
                    effort: None,
                },
            );

            let mut inherit = picker.entries[0].clone();
            inherit.name = "inherit coordinator".to_string();
            inherit.options[0].provider = "inherit".to_string();
            inherit.options[0].detail = if global_scope {
                "global default: inherit coordinator"
            } else {
                "session: bypass global default"
            }
            .to_string();
            inherit.action = PickerAction::AgentModelChoice {
                target,
                clear_override: false,
            };
            inherit.is_current = is_inherit_saved;
            picker.entries.insert(1, inherit);
        }

        let scope_prefix = if global_scope {
            "[global]"
        } else {
            "[session]"
        };
        for entry in &mut picker.entries {
            for option in &mut entry.options {
                let clean = option
                    .detail
                    .strip_prefix("[global] ")
                    .or_else(|| option.detail.strip_prefix("[session] "))
                    .unwrap_or(option.detail.as_str())
                    .to_string();
                option.detail = format!("{scope_prefix} {clean}");
            }
        }

        if target == AgentModelTarget::Memory {
            for entry in &mut picker.entries {
                for option in &mut entry.options {
                    if !option.detail.starts_with("Extraction only; recall uses Jev.") {
                        option.detail =
                            format!("Extraction only; recall uses Jev. {}", option.detail);
                    }
                }
            }
        }

        picker.filtered = (0..picker.entries.len()).collect();
        picker.selected = picker
            .entries
            .iter()
            .position(|entry| entry.is_current)
            .unwrap_or(0);
        picker.column = 0;
        if !picker.preview {
            picker.filter.clear();
        }
    }
}
