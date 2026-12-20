/// Issue #1504: the effort chip must follow the effort the server reports for
/// the switched-to model: adopt a new level, clear on `None`, and leave the
/// running model's effort untouched when the switch fails.
#[test]
fn test_remote_model_changed_updates_reasoning_effort() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    app.is_remote = true;

    app.remote_reasoning_effort = Some("medium".to_string());
    app.handle_server_event(model_changed_event(None, Some("high")), &mut remote);
    assert_eq!(app.remote_reasoning_effort.as_deref(), Some("high"));

    app.handle_server_event(model_changed_event(None, None), &mut remote);
    assert!(
        app.remote_reasoning_effort.is_none(),
        "a switch to a model without effort must clear the chip"
    );

    app.remote_reasoning_effort = Some("low".to_string());
    app.handle_server_event(
        model_changed_event(Some("switch failed"), None),
        &mut remote,
    );
    assert_eq!(
        app.remote_reasoning_effort.as_deref(),
        Some("low"),
        "a failed switch keeps the running model's effort"
    );
}

#[test]
fn test_rayu_missing_credentials_stops_auto_poke_and_never_offers_sibling_rayu_model() {
    with_temp_rayu_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        app.is_remote = true;
        app.remote_provider_name = Some("Rayu".to_string());
        app.remote_provider_model = Some("deepseek-v3.2".to_string());
        app.remote_model_options = vec![
            crate::provider::ModelRoute {
                model: "deepseek-v3.2".to_string(),
                provider: "Rayu".to_string(),
                api_method: "rayu".to_string(),
                available: true,
                presentation: None,
                detail: String::new(),
                usage: None,
                cheapness: None,
                access: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-6.1-sol".to_string(),
                provider: "Rayu".to_string(),
                api_method: "rayu".to_string(),
                available: true,
                presentation: None,
                detail: String::new(),
                usage: None,
                cheapness: None,
                access: None,
            },
        ];
        app.auto_poke_incomplete_todos = true;
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Finish benchmark".to_string(),
                status: "in_progress".to_string(),
                ..Default::default()
            }],
        )
        .unwrap();
        app.rate_limit_pending_message = None;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;

        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 42,
                message: "No Rayu credentials available: sign in with /login rayu or set RAYU_API_KEY"
                    .to_string(),
                retry_after_secs: None,
            },
            &mut remote,
        );

        assert!(
            !app.auto_poke_incomplete_todos,
            "missing Rayu credentials must disable auto-poke instead of burning pokes"
        );
        assert!(
            app.queued_messages.is_empty(),
            "missing Rayu credentials must not queue immediate todo pokes"
        );
        assert!(
            app.pending_fallback_offer.is_none(),
            "missing Rayu credentials must not suggest switching to a sibling Rayu model"
        );
    });
}

#[test]
fn test_transient_rayu_refresh_exhaustion_suspends_immediate_auto_poke_and_keeps_todos() {
    with_temp_rayu_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        app.is_remote = true;
        app.auto_poke_incomplete_todos = true;
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                id: "todo-1".to_string(),
                content: "Finish benchmark".to_string(),
                status: "in_progress".to_string(),
                ..Default::default()
            }],
        )
        .unwrap();
        app.rate_limit_pending_message = None;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;

        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 43,
                message: "Could not renew your Rayu session temporarily (HTTP 503). Your login is still saved — retrying shortly.".to_string(),
                retry_after_secs: None,
            },
            &mut remote,
        );

        assert!(
            app.queued_messages.is_empty(),
            "transient refresh exhaustion must not immediately burn an auto-poke"
        );
        assert!(
            app.auto_poke_incomplete_todos,
            "transient refresh failure must preserve auto-poke setting for future recovery"
        );
    });
}
