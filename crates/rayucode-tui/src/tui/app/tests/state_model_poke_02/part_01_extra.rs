#[test]
fn test_agent_model_picker_inherit_row_uses_provider_default_when_inherited_model_is_unknown() {
    with_temp_rayu_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models(&mut app);
        app.remote_provider_model = None;
        app.open_agent_model_picker(crate::tui::AgentModelTarget::Swarm);

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("agent model picker should open");
        let default_entry = picker.entries.first().expect("use default row should exist");
        let inherit_entry = picker
            .entries
            .get(1)
            .expect("inherit main model row should exist");

        assert_eq!(default_entry.name, "Use default");
        assert!(default_entry.options[0].detail.contains("provider default"));
        assert!(matches!(
            default_entry.action,
            crate::tui::PickerAction::AgentModelChoice {
                target: crate::tui::AgentModelTarget::Swarm,
                clear_override: true,
            }
        ));
        assert_eq!(inherit_entry.name, "Inherit main model");
        assert!(matches!(
            inherit_entry.action,
            crate::tui::PickerAction::AgentModelChoice {
                target: crate::tui::AgentModelTarget::Swarm,
                clear_override: false,
            }
        ));
    });
}

#[test]
fn test_agent_singular_alias_and_subagent_model_share_one_picker_and_scope_toggle() {
    with_temp_rayu_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models(&mut app);

        // `/agent` opens the role picker with the Subagent Model row first.
        app.input = "/agent".to_string();
        app.submit_input();
        let role_picker = app
            .inline_interactive_state
            .as_ref()
            .expect("/agent should open role picker");
        assert_eq!(role_picker.entries[0].name, "Subagent Model [session]");
        assert!(matches!(
            role_picker.entries[0].action,
            crate::tui::PickerAction::AgentTarget(crate::tui::AgentModelTarget::Swarm)
        ));

        // Selecting Subagent Model opens the shared picker (Use default + Inherit main model + routes).
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        let from_agent_names: Vec<String> = app
            .inline_interactive_state
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .take(2)
            .map(|e| e.name.clone())
            .collect();
        assert_eq!(from_agent_names, vec!["Use default", "Inherit main model"]);

        // `/subagent-model` opens the exact same shared picker via `open_agent_model_picker`.
        app.inline_interactive_state = None;
        app.agent_models_global_scope = false;
        app.open_agent_model_picker(crate::tui::AgentModelTarget::Swarm);
        let from_subagent_model = app
            .inline_interactive_state
            .as_ref()
            .expect("/subagent-model should open shared picker");
        assert_eq!(from_subagent_model.entries[0].name, "Use default");
        assert_eq!(from_subagent_model.entries[1].name, "Inherit main model");
        assert!(!app.agent_models_global_scope);

        // Ctrl+G switches the shared picker to global scope and selects Inherit main model.
        app.handle_inline_interactive_key(KeyCode::Char('g'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(app.agent_models_global_scope);
        app.is_remote = false;
        {
            let picker = app.inline_interactive_state.as_mut().unwrap();
            assert!(picker.entries[0].options[0].detail.starts_with("[global]"));
            picker.selected = 1; // Inherit main model
        }
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(
            crate::config::Config::load().agents.swarm_model.as_deref(),
            Some("inherit")
        );

        // Reopen in global scope and choose Use default -> clears global pin.
        configure_test_remote_models(&mut app);
        app.agent_models_global_scope = true;
        app.open_agent_model_picker(crate::tui::AgentModelTarget::Swarm);
        app.is_remote = false;
        app.inline_interactive_state.as_mut().unwrap().selected = 0; // Use default
        app.handle_inline_interactive_key(KeyCode::Enter, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(crate::config::Config::load().agents.swarm_model, None);
    });
}

#[test]
fn test_subagent_picker_highlights_saved_profile_without_false_conflict_and_preserves_effort() {
    with_temp_rayu_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models(&mut app);
        app.session
            .upsert_session_agent_profile(crate::config::AgentProfile {
                name: "coder".to_string(),
                model: "openai-api:gpt-5.4".to_string(),
                description: "Code worker".to_string(),
                effort: Some("high".to_string()),
            })
            .unwrap();
        app.session
            .set_agent_model_override("swarm", Some("profile:coder".to_string()))
            .unwrap();

        // Status resolves the profile once with its name & effort and reports no false conflict.
        let (decision, conflict) =
            crate::tui::app::inline_interactive::resolve_tui_subagent_decision(&app, false, false);
        assert!(
            conflict.is_none(),
            "synced canonical+legacy profile pin must never be reported as a conflict: {conflict:?}"
        );
        let decision = decision.expect("profile:coder should resolve cleanly");
        assert_eq!(decision.profile_name.as_deref(), Some("coder"));
        assert_eq!(decision.effort.as_deref(), Some("high"));

        // Reopening the shared picker highlights `profile:coder` and does not add a bogus saved-override row.
        app.open_agent_model_picker(crate::tui::AgentModelTarget::Swarm);
        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("picker should open");
        let profile_row = picker
            .entries
            .iter()
            .find(|e| e.name == "profile:coder")
            .expect("profile:coder row should exist");
        assert!(profile_row.is_current, "profile:coder must be highlighted as current");
        assert!(
            !picker
                .entries
                .iter()
                .any(|e| e.options.iter().any(|o| o.provider == "saved override")),
            "matching profile row must not duplicate a synthetic saved override row"
        );
    });
}

#[test]
fn test_remote_subagent_model_preview_enter_dispatches_set_agent_model_and_ctrl_g_toggles_scope() {
    with_temp_rayu_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _rt_guard = rt.enter();
        let mut app = create_test_app();
        configure_test_remote_models(&mut app);
        app.is_remote = true;

        // Typing `/subagent-model` opens preview mode.
        app.input = "/subagent-model".to_string();
        app.cursor_pos = app.input.len();
        app.sync_model_picker_preview_from_input();
        assert!(
            app.inline_interactive_state
                .as_ref()
                .is_some_and(|p| p.preview),
            "/subagent-model should open inline preview"
        );
        // Move to row 1 (`Inherit main model`) and press Enter while in preview!
        app.inline_interactive_state.as_mut().unwrap().selected = 1;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote))
            .unwrap();
        assert!(
            app.pending_agent_model_request_id.is_some(),
            "Enter from /subagent-model preview in remote mode must dispatch Request::SetAgentModel"
        );
        assert!(app.inline_interactive_state.is_none());

        // Ctrl+G while in `/subagent-model` preview switches scope from session to global.
        app.agent_models_global_scope = false;
        app.input = "/subagent-model".to_string();
        app.cursor_pos = app.input.len();
        app.sync_model_picker_preview_from_input();
        assert!(
            app.inline_interactive_state
                .as_ref()
                .is_some_and(|p| p.preview)
        );
        rt.block_on(app.handle_remote_key(KeyCode::Char('g'), KeyModifiers::CONTROL, &mut remote))
            .unwrap();
        assert!(
            app.agent_models_global_scope,
            "Ctrl+G in /subagent-model preview must toggle to global scope"
        );
        assert!(
            app.inline_interactive_state
                .as_ref()
                .is_some_and(|p| !p.preview),
            "Ctrl+G should focus the reopened picker in the toggled scope"
        );
    });
}
