use super::*;
use crate::storage::lock_test_env;
use tempfile::tempdir;

struct RayuHomeReset(Option<std::ffi::OsString>);
impl Drop for RayuHomeReset {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => unsafe { std::env::set_var("RAYU_HOME", v) },
            None => unsafe { std::env::remove_var("RAYU_HOME") },
        }
        Config::invalidate_cache();
    }
}

#[test]
fn patch_preserves_comments_and_rejects_invalid_keys_without_touching_disk() {
    let _guard = lock_test_env();
    let home = tempdir().unwrap();
    let _reset = RayuHomeReset(std::env::var_os("RAYU_HOME"));
    unsafe {
        std::env::set_var("RAYU_HOME", home.path());
    }
    Config::invalidate_cache();

    let config_path = home.path().join("config.toml");
    let initial = "# User custom header\n[display]\nemoji = true # keep comment\n\n[providers.my-gw]\ntype = \"openai-compatible\"\nbase_url = \"https://example.test/v1\"\napi_key = \"sk-secret-must-not-leak\"\n\n[safety]\ntelegram_bot_token = \"tg-secret-token\"\nemail_password = \"smtp-secret-pass\"\n";
    std::fs::write(&config_path, initial).unwrap();
    Config::invalidate_cache();

    let snap = read_curated_config(None).unwrap();
    assert_eq!(snap.sections.len(), CURATED_CONFIG_SECTIONS.len());
    assert!(snap.values.contains_key("ambient.enabled"));
    let serialized = serde_json::to_string(&snap.values).unwrap();
    assert!(!serialized.contains("sk-secret-must-not-leak"));
    assert!(!serialized.contains("tg-secret-token"));
    assert!(!serialized.contains("smtp-secret-pass"));
    assert_eq!(snap.values.get("display.emoji"), Some(&json!(true)));

    // Secret/unknown keys must fail without editing disk
    let mut bad_secret = Map::new();
    bad_secret.insert("provider.api_key".into(), json!("hacked"));
    assert!(patch_curated_config(&bad_secret).is_err());
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), initial);

    let mut bad_type = Map::new();
    bad_type.insert("display.emoji".into(), json!("not-a-bool"));
    assert!(patch_curated_config(&bad_type).is_err());
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), initial);

    let mut bad_enum = Map::new();
    bad_enum.insert("compaction.mode".into(), json!("bogus_mode"));
    assert!(patch_curated_config(&bad_enum).is_err());
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), initial);

    // Valid patch preserves comments and untouched sections while updating only target field
    let mut good = Map::new();
    good.insert("display.emoji".into(), json!(false));
    good.insert("compaction.mode".into(), json!("proactive"));
    let outcome = patch_curated_config(&good).unwrap();
    assert_eq!(
        outcome.changed_keys,
        vec!["compaction.mode".to_string(), "display.emoji".to_string()]
    );
    assert!(!outcome.requires_restart);
    assert_eq!(
        outcome.snapshot.values.get("display.emoji"),
        Some(&json!(false))
    );
    assert_eq!(
        outcome.snapshot.values.get("compaction.mode"),
        Some(&json!("proactive"))
    );

    let updated = std::fs::read_to_string(&config_path).unwrap();
    assert!(updated.contains("# User custom header"));
    assert!(updated.contains("emoji = false # keep comment"));
    assert!(updated.contains("[providers.my-gw]"));
    assert!(updated.contains("sk-secret-must-not-leak"));

    // Verify in-process config cache sees the update immediately
    assert!(!crate::config::config().display.emoji);
    assert_eq!(
        crate::config::config().compaction.mode,
        super::super::CompactionMode::Proactive
    );
}

#[test]
fn patch_tracks_restart_required_and_supports_creating_missing_file() {
    let _guard = lock_test_env();
    let home = tempdir().unwrap();
    let _reset = RayuHomeReset(std::env::var_os("RAYU_HOME"));
    unsafe {
        std::env::set_var("RAYU_HOME", home.path());
    }
    Config::invalidate_cache();

    let config_path = home.path().join("config.toml");
    assert!(!config_path.exists());

    let mut patch = Map::new();
    patch.insert("features.check_updates".into(), json!(false));
    patch.insert("provider.default_model".into(), json!("claude-sonnet-4-6"));
    let outcome = patch_curated_config(&patch).unwrap();
    assert!(config_path.exists());
    assert!(outcome.requires_restart);
    assert!(
        outcome
            .changed_keys
            .contains(&"features.check_updates".to_string())
    );
    assert!(
        outcome
            .changed_keys
            .contains(&"provider.default_model".to_string())
    );
    assert_eq!(
        outcome.snapshot.values.get("provider.default_model"),
        Some(&json!("claude-sonnet-4-6"))
    );

    // Clearing nullable string field removes it cleanly
    let mut clear = Map::new();
    clear.insert("provider.default_model".into(), Value::Null);
    let cleared = patch_curated_config(&clear).unwrap();
    assert_eq!(
        cleared.snapshot.values.get("provider.default_model"),
        Some(&Value::Null)
    );
    assert_eq!(
        cleared.changed_keys,
        vec!["provider.default_model".to_string()]
    );
    assert!(!cleared.requires_restart);
}

#[test]
fn read_curated_config_filters_sections_and_rejects_unknown_sections() {
    let _guard = lock_test_env();
    let home = tempdir().unwrap();
    let _reset = RayuHomeReset(std::env::var_os("RAYU_HOME"));
    unsafe {
        std::env::set_var("RAYU_HOME", home.path());
    }
    Config::invalidate_cache();

    let snap = read_curated_config(Some(&["display".into(), "compaction".into()])).unwrap();
    assert_eq!(snap.sections, vec!["display", "compaction"]);
    assert!(
        snap.schema
            .iter()
            .all(|f| f.section == "display" || f.section == "compaction")
    );
    assert!(
        snap.values
            .keys()
            .all(|k| k.starts_with("display.") || k.starts_with("compaction."))
    );

    assert!(read_curated_config(Some(&["providers".into()])).is_err());
    assert!(read_curated_config(Some(&["auth".into()])).is_err());
}

#[test]
fn rayu_only_mode_hides_and_blocks_third_party_provider_config_keys() {
    let _guard = lock_test_env();
    let _rayu_only = crate::rayu::scoped_other_providers_enabled_for_tests(false);
    let home = tempdir().unwrap();
    let _reset = RayuHomeReset(std::env::var_os("RAYU_HOME"));
    unsafe {
        std::env::set_var("RAYU_HOME", home.path());
    }
    Config::invalidate_cache();

    let snap = read_curated_config(Some(&["provider".into()])).unwrap();
    assert!(!snap.values.contains_key("provider.default_provider"));
    assert!(!snap.values.contains_key("provider.openai_service_tier"));
    assert!(!snap.values.contains_key("provider.openai_transport"));
    assert!(snap.values.contains_key("provider.default_model"));
    assert!(snap.values.contains_key("provider.anthropic_cache_ttl_1h"));
    assert!(
        snap.values
            .contains_key("provider.anthropic_reasoning_effort")
    );
    assert!(snap.values.contains_key("provider.openai_reasoning_effort"));

    let mut bad_provider = Map::new();
    bad_provider.insert("provider.default_provider".into(), json!("openai"));
    assert!(patch_curated_config(&bad_provider).is_err());

    let mut bad_transport = Map::new();
    bad_transport.insert("provider.openai_transport".into(), json!("websocket"));
    assert!(patch_curated_config(&bad_transport).is_err());

    let mut bad_tier = Map::new();
    bad_tier.insert("provider.openai_service_tier".into(), json!("priority"));
    assert!(patch_curated_config(&bad_tier).is_err());

    // Resetting legacy default_provider back to null or "rayu" remains allowed.
    let mut reset_provider = Map::new();
    reset_provider.insert("provider.default_provider".into(), Value::Null);
    assert!(patch_curated_config(&reset_provider).is_ok());
}
