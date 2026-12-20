#[test]
fn test_model_picker_remote_falls_back_to_current_model_when_catalog_empty() {
    // Temp home: an empty remote catalog triggers hydration of the persisted
    // remote catalog cache, so a shared test home would replace the fallback
    // entry with whatever routes another test cached.
    with_temp_rayu_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("openrouter".to_string());
        app.remote_provider_model = Some("anthropic/claude-sonnet-4".to_string());
        app.remote_available_entries.clear();
        app.remote_model_options.clear();

        app.open_model_picker();

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("model picker should open with current-model fallback");

        assert_eq!(picker.entries.len(), 1);
        assert_eq!(picker.entries[0].name, "anthropic/claude-sonnet-4");
        assert_eq!(picker.entries[0].options.len(), 1);
        assert_eq!(picker.entries[0].options[0].provider, "openrouter");
        assert_eq!(picker.entries[0].options[0].api_method, "current");
        assert!(picker.entries[0].options[0].available);
    });
}
