//! Tests for the pure Claude Desktop profile layer. Both OS layouts run on any
//! host because the roots are injected.

use super::*;
use serde_json::{Value, json};
use std::path::PathBuf;

const BASE_URL: &str = "http://127.0.0.1:7645";
const API_KEY: &str = "test-token";
const BRIDGE_PORT: u16 = 7645;

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    local: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path().join("home");
    let local = dir.path().join("LocalAppData");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&local).expect("local");
    Fixture {
        _dir: dir,
        home,
        local,
    }
}

fn mac_targets(f: &Fixture) -> Targets {
    targets_for(Os::Mac, &f.home, Some(&f.local)).expect("mac targets")
}

fn windows_targets(f: &Fixture) -> Targets {
    targets_for(Os::Windows, &f.home, Some(&f.local)).expect("windows targets")
}

fn read(path: &Path) -> Value {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn write(path: &Path, value: Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent");
    }
    std::fs::write(path, serde_json::to_vec_pretty(&value).expect("encode")).expect("write");
}

fn catalog() -> Vec<CatalogRow> {
    vec![
        CatalogRow {
            id: "claude-sonnet-5".to_string(),
            label: "DeepSeek Flash".to_string(),
            family_tier: "sonnet".to_string(),
            is_family_default: true,
        },
        CatalogRow {
            id: "claude-fable-5".to_string(),
            label: "GLM 5.4".to_string(),
            family_tier: "fable".to_string(),
            is_family_default: true,
        },
        CatalogRow {
            id: "claude-haiku-5.5".to_string(),
            label: "claude-haiku-5.5".to_string(),
            family_tier: String::new(),
            is_family_default: false,
        },
    ]
}

#[test]
fn linux_is_rejected() {
    let f = fixture();
    let error = targets_for(Os::Linux, &f.home, Some(&f.local)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("only available on macOS and Windows"),
        "unexpected error: {error}"
    );
}

#[test]
fn macos_layout_uses_application_support() {
    let f = fixture();
    let targets = mac_targets(&f);
    let base = f.home.join("Library").join("Application Support");
    assert_eq!(
        targets.normal_configs,
        vec![base.join("Claude").join("claude_desktop_config.json")]
    );
    assert_eq!(targets.third_party.len(), 1);
    let third = &targets.third_party[0];
    assert_eq!(
        third.desktop_config,
        base.join("Claude-3p").join("claude_desktop_config.json")
    );
    assert_eq!(
        third.meta,
        base.join("Claude-3p")
            .join("configLibrary")
            .join("_meta.json")
    );
    assert_eq!(
        third.profile,
        base.join("Claude-3p")
            .join("configLibrary")
            .join(format!("{PROFILE_ID}.json"))
    );
}

#[test]
fn windows_layout_prefers_existing_nest_and_3p_directories() {
    let f = fixture();
    let targets = windows_targets(&f);
    assert_eq!(
        targets.normal_configs,
        vec![f.local.join("Claude").join("claude_desktop_config.json")]
    );
    assert_eq!(
        targets.third_party[0].desktop_config,
        f.local.join("Claude-3p").join("claude_desktop_config.json")
    );

    std::fs::create_dir_all(f.local.join("Claude Nest")).expect("nest");
    std::fs::create_dir_all(f.local.join("Claude Nest-3p")).expect("nest 3p");
    let targets = windows_targets(&f);
    assert_eq!(
        targets.normal_configs,
        vec![
            f.local
                .join("Claude Nest")
                .join("claude_desktop_config.json")
        ]
    );
    assert_eq!(
        targets.third_party[0].desktop_config,
        f.local
            .join("Claude Nest-3p")
            .join("claude_desktop_config.json")
    );
}

#[test]
fn windows_without_localappdata_errors() {
    let f = fixture();
    let error = targets_for(Os::Windows, &f.home, None).unwrap_err();
    assert!(
        error.to_string().contains("LOCALAPPDATA"),
        "unexpected error: {error}"
    );
}

#[test]
fn configure_writes_every_profile_key_and_deployment_mode() {
    let f = fixture();
    let targets = mac_targets(&f);
    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");

    let third = &targets.third_party[0];
    let profile = read(&third.profile);
    assert_eq!(profile["inferenceProvider"], json!("gateway"));
    assert_eq!(profile["inferenceGatewayBaseUrl"], json!(BASE_URL));
    assert_eq!(profile["inferenceGatewayApiKey"], json!(API_KEY));
    assert_eq!(profile["inferenceGatewayAuthScheme"], json!("bearer"));
    assert_eq!(profile["deploymentDisplayName"], json!(PROFILE_NAME));
    assert_eq!(profile["chatTabEnabled"], json!(true));
    assert_eq!(profile["disableDeploymentModeChooser"], json!(true));
    assert_eq!(profile["coworkEgressAllowedHosts"], json!(["*"]));
    assert_eq!(profile["disableEssentialTelemetry"], json!(true));
    assert_eq!(profile["disableNonessentialTelemetry"], json!(true));
    assert_eq!(profile["autoModeEnabled"], json!(true));
    assert_eq!(
        profile["inferenceModels"],
        json!([
            {
                "name": "claude-sonnet-5",
                "labelOverride": "DeepSeek Flash",
                "anthropicFamilyTier": "sonnet",
                "isFamilyDefault": true
            },
            {
                "name": "claude-fable-5",
                "labelOverride": "GLM 5.4",
                "anthropicFamilyTier": "fable",
                "isFamilyDefault": true
            },
            { "name": "claude-haiku-5.5" }
        ])
    );
    assert!(
        profile["inferenceModels"]
            .as_array()
            .expect("models")
            .iter()
            .all(|entry| entry.get("behavesAs").is_none()),
        "behavesAs must not be written: {}",
        profile["inferenceModels"]
    );

    let meta = read(&third.meta);
    assert_eq!(meta["appliedId"], json!(PROFILE_ID));
    assert_eq!(
        meta["entries"],
        json!([{ "id": PROFILE_ID, "name": PROFILE_NAME }])
    );

    assert_eq!(read(&third.desktop_config)["deploymentMode"], json!("3p"));
    for path in &targets.normal_configs {
        assert_eq!(read(path)["deploymentMode"], json!("3p"));
    }
}

#[test]
fn configure_omits_inference_models_when_catalog_is_empty() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];
    write(&third.profile, json!({ "inferenceModels": ["stale"] }));

    configure(&targets, BASE_URL, API_KEY, false, &[]).expect("configure");

    let profile = read(&third.profile);
    assert!(
        profile.get("inferenceModels").is_none(),
        "stale inferenceModels survived: {profile}"
    );
    assert_eq!(profile["autoModeEnabled"], json!(false));
}

#[test]
fn configure_preserves_unknown_user_keys_and_other_entries() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    write(
        &third.desktop_config,
        json!({ "userOwned": true, "mcpServers": { "fs": { "command": "npx" } } }),
    );
    write(
        &third.meta,
        json!({
            "appliedId": "custom",
            "entries": [{ "id": "custom", "name": "Custom" }],
            "extra": 1
        }),
    );
    write(
        &third.profile,
        json!({ "userOwned": { "keep": true }, "theme": "dark" }),
    );
    let normal = &targets.normal_configs[0];
    write(normal, json!({ "userOwnedNormal": "yes" }));

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");

    let desktop = read(&third.desktop_config);
    assert_eq!(desktop["userOwned"], json!(true));
    assert_eq!(desktop["mcpServers"]["fs"]["command"], json!("npx"));
    assert_eq!(desktop["deploymentMode"], json!("3p"));

    let meta = read(&third.meta);
    assert_eq!(meta["appliedId"], json!(PROFILE_ID));
    assert_eq!(meta["extra"], json!(1));
    assert_eq!(
        meta["entries"],
        json!([
            { "id": "custom", "name": "Custom" },
            { "id": PROFILE_ID, "name": PROFILE_NAME }
        ])
    );

    let profile = read(&third.profile);
    assert_eq!(profile["userOwned"]["keep"], json!(true));
    assert_eq!(profile["theme"], json!("dark"));

    let normal = read(normal);
    assert_eq!(normal["userOwnedNormal"], json!("yes"));
    assert_eq!(normal["deploymentMode"], json!("3p"));
}

#[test]
fn configure_is_idempotent_and_does_not_duplicate_meta_entries() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("first");
    let first = std::fs::read(&third.profile).expect("read");
    let first_meta = std::fs::read(&third.meta).expect("read");

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("second");
    assert_eq!(std::fs::read(&third.profile).expect("read"), first);
    assert_eq!(std::fs::read(&third.meta).expect("read"), first_meta);
    assert_eq!(read(&third.meta)["entries"].as_array().unwrap().len(), 1);
}

#[test]
fn invalid_json_errors_and_leaves_the_file_untouched() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];
    let malformed = b"{\"deploymentMode\":";
    std::fs::create_dir_all(third.desktop_config.parent().unwrap()).expect("parent");
    std::fs::write(&third.desktop_config, malformed).expect("write malformed");

    let error = configure(&targets, BASE_URL, API_KEY, true, &catalog()).unwrap_err();
    assert!(
        format!("{error:#}").contains("parse Claude Desktop settings"),
        "unexpected error: {error:#}"
    );
    assert_eq!(
        std::fs::read(&third.desktop_config).expect("read"),
        malformed.to_vec()
    );
    // Third-party assets written before the failing file stay in place, but the
    // normal config is only written after them, so nothing is half-switched.
    assert!(!uses_bridge(&targets));
}

#[test]
fn invalid_json_in_normal_config_errors_before_normal_write() {
    let f = fixture();
    let targets = mac_targets(&f);
    let normal = &targets.normal_configs[0];
    std::fs::create_dir_all(normal.parent().unwrap()).expect("parent");
    std::fs::write(normal, b"{nope").expect("write");

    assert!(configure(&targets, BASE_URL, API_KEY, true, &catalog()).is_err());
    assert_eq!(std::fs::read(normal).expect("read"), b"{nope".to_vec());
}

#[test]
fn restore_removes_only_rayu_state_and_keeps_user_values() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    let mut profile = read(&third.profile);
    profile["userOwned"] = json!("keep");
    profile["inferenceGatewayApiKey"] = json!("keep-me");
    write(&third.profile, profile);
    let mut meta = read(&third.meta);
    meta["entries"] = json!([
        { "id": "custom", "name": "Custom" },
        { "id": PROFILE_ID, "name": PROFILE_NAME }
    ]);
    write(&third.meta, meta);

    restore(&targets).expect("restore");

    for path in &targets.normal_configs {
        assert_eq!(read(path)["deploymentMode"], json!("1p"));
    }
    assert_eq!(read(&third.desktop_config)["deploymentMode"], json!("1p"));

    let meta = read(&third.meta);
    assert!(
        meta.get("appliedId").is_none(),
        "appliedId survived: {meta}"
    );
    assert_eq!(
        meta["entries"],
        json!([{ "id": "custom", "name": "Custom" }])
    );

    let profile = read(&third.profile);
    assert_eq!(profile["disableDeploymentModeChooser"], json!(false));
    assert_eq!(profile["userOwned"], json!("keep"));
    assert_eq!(profile["inferenceGatewayApiKey"], json!("keep-me"));
    for key in INJECTED_PROFILE_KEYS {
        assert!(
            profile.get(key).is_none(),
            "{key} survived restore: {profile}"
        );
    }
    assert!(!uses_bridge(&targets));
    assert!(!is_configured(&targets, BASE_URL, true));
}

#[test]
fn restore_leaves_foreign_meta_and_missing_files_alone() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    let foreign = json!({ "appliedId": "someone-else", "entries": [{ "id": "x", "name": "X" }] });
    write(&third.meta, foreign.clone());

    restore(&targets).expect("restore");

    assert_eq!(read(&third.meta), foreign);
    // Files that did not exist must not be created by restore.
    assert!(!third.profile.exists());
    assert!(!third.desktop_config.exists());
    for path in &targets.normal_configs {
        assert!(!path.exists());
    }
}

#[test]
fn uses_bridge_requires_exact_loopback_url() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    assert!(uses_bridge(&targets));
    assert!(is_configured(&targets, BASE_URL, true));
    assert!(!is_configured(&targets, BASE_URL, false));

    for bad in [
        "https://127.0.0.1:7645",
        "http://127.0.0.1:7646",
        "http://localhost:7645",
        "http://127.0.0.1:7645/",
        "http://127.0.0.1:7645/v1",
        "http://127.0.0.1:7645?x=1",
        "http://user@127.0.0.1:7645",
        "http://10.0.0.1:7645",
        "http://127.0.0.1",
    ] {
        let mut profile = read(&third.profile);
        profile["inferenceGatewayBaseUrl"] = json!(bad);
        write(&third.profile, profile);
        assert!(
            !uses_bridge(&targets),
            "{bad} should not count as the Rayu bridge"
        );
        assert!(!is_configured(&targets, BASE_URL, true));
    }
}

#[test]
fn uses_bridge_tracks_deployment_mode_and_applied_profile() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    assert!(uses_bridge(&targets));

    let mut normal = read(&targets.normal_configs[0]);
    normal["deploymentMode"] = json!("1p");
    write(&targets.normal_configs[0], normal);
    assert!(!uses_bridge(&targets));

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    let mut desktop = read(&third.desktop_config);
    desktop["deploymentMode"] = json!("1p");
    write(&third.desktop_config, desktop);
    assert!(!uses_bridge(&targets));

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    write(&third.meta, json!({ "appliedId": "other" }));
    assert!(!uses_bridge(&targets));
    assert!(!is_configured(&targets, BASE_URL, true));
}

#[test]
fn is_configured_requires_auxiliary_settings() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    let mutations: Vec<(&str, Value)> = vec![
        ("inferenceGatewayApiKey", json!("")),
        ("deploymentDisplayName", json!("Other")),
        ("coworkEgressAllowedHosts", json!(["github.com"])),
        ("disableEssentialTelemetry", json!(false)),
        ("disableNonessentialTelemetry", json!(false)),
        ("autoModeEnabled", json!(false)),
    ];

    for (key, value) in mutations {
        configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
        assert!(is_configured(&targets, BASE_URL, true));
        let mut profile = read(&third.profile);
        profile[key] = value;
        write(&third.profile, profile);
        assert!(
            !is_configured(&targets, BASE_URL, true),
            "{key} drift should force reconfiguration"
        );
        // Core routing is untouched, so the bridge keeps serving.
        assert!(uses_bridge(&targets), "{key} drift broke routing");
    }
}

#[test]
fn backup_is_kept_once_with_the_original_content() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];
    let original = serde_json::to_vec_pretty(&json!({ "before": "rayu" })).unwrap();
    std::fs::create_dir_all(third.desktop_config.parent().unwrap()).expect("parent");
    std::fs::write(&third.desktop_config, &original).expect("write");

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    let backup = third
        .desktop_config
        .with_file_name("claude_desktop_config.json.rayu-backup");
    assert_eq!(std::fs::read(&backup).expect("backup"), original);

    // A second configure must not overwrite the original snapshot.
    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    assert_eq!(std::fs::read(&backup).expect("backup"), original);
}

#[test]
fn profile_file_is_owner_only_on_unix() {
    let f = fixture();
    let targets = mac_targets(&f);
    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&targets.third_party[0].profile)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "profile with the API key must be owner-only");
    }
}

#[test]
fn windows_layout_configure_and_restore_round_trip() {
    let f = fixture();
    let targets = windows_targets(&f);
    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    assert!(uses_bridge(&targets));
    assert!(is_configured(&targets, BASE_URL, true));

    restore(&targets).expect("restore");
    assert!(!uses_bridge(&targets));
}

#[test]
fn blank_files_are_treated_as_empty_objects() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];
    std::fs::create_dir_all(third.meta.parent().unwrap()).expect("parent");
    std::fs::write(&third.meta, b"  \n").expect("blank meta");

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    assert_eq!(read(&third.meta)["appliedId"], json!(PROFILE_ID));
}

#[test]
fn non_object_json_is_rejected() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];
    std::fs::create_dir_all(third.desktop_config.parent().unwrap()).expect("parent");
    std::fs::write(&third.desktop_config, b"[]").expect("write array");

    let error = configure(&targets, BASE_URL, API_KEY, true, &catalog()).unwrap_err();
    assert!(
        format!("{error:#}").contains("expected a JSON object"),
        "unexpected error: {error:#}"
    );
}

#[test]
fn sync_models_replaces_only_the_model_list_of_a_rayu_profile() {
    let f = fixture();
    let targets = mac_targets(&f);
    configure(&targets, BASE_URL, API_KEY, true, &catalog()[..1]).expect("configure");
    let third = &targets.third_party[0];
    let mut profile = read(&third.profile);
    profile["userKey"] = json!("kept");
    write(&third.profile, profile);

    sync_models(&targets, BRIDGE_PORT, &catalog()).expect("sync");

    let profile = read(&third.profile);
    let names: Vec<&str> = profile["inferenceModels"]
        .as_array()
        .expect("models")
        .iter()
        .map(|entry| entry["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        ["claude-sonnet-5", "claude-fable-5", "claude-haiku-5.5"]
    );
    assert_eq!(profile["userKey"], json!("kept"));
    assert_eq!(profile["inferenceGatewayApiKey"], json!(API_KEY));
    assert_eq!(profile["autoModeEnabled"], json!(true));
}

#[test]
fn sync_models_leaves_restored_profiles_and_empty_catalogs_alone() {
    let f = fixture();
    let targets = mac_targets(&f);
    let third = &targets.third_party[0];

    // Never configured: nothing is created.
    sync_models(&targets, BRIDGE_PORT, &catalog()).expect("sync");
    assert!(!third.profile.exists());

    configure(&targets, BASE_URL, API_KEY, true, &catalog()[..1]).expect("configure");
    let before = std::fs::read(&third.profile).expect("profile");

    // A failed catalog read must not wipe the pinned list.
    sync_models(&targets, BRIDGE_PORT, &[]).expect("sync");
    assert_eq!(std::fs::read(&third.profile).expect("profile"), before);

    // Another bridge port is not ours.
    sync_models(&targets, BRIDGE_PORT + 1, &catalog()).expect("sync");
    assert_eq!(std::fs::read(&third.profile).expect("profile"), before);

    // After restore the profile belongs to the user again.
    restore(&targets).expect("restore");
    let restored = std::fs::read(&third.profile).expect("profile");
    sync_models(&targets, BRIDGE_PORT, &catalog()).expect("sync");
    assert_eq!(std::fs::read(&third.profile).expect("profile"), restored);
}

#[test]
fn windows_msix_package_cache_is_configured_synced_and_restored() {
    let f = fixture();
    let pkg = f.local.join("Packages").join("Claude_pzs8sxrjxfjjc");
    std::fs::create_dir_all(&pkg).expect("msix package dir");

    let targets = windows_targets(&f);
    // Classic `%LOCALAPPDATA%` + MSIX `LocalCache\Local` + MSIX `LocalCache\Roaming`
    assert_eq!(targets.normal_configs.len(), 3);
    assert_eq!(targets.third_party.len(), 3);

    configure(&targets, BASE_URL, API_KEY, true, &catalog()[..1]).expect("configure");
    assert!(uses_bridge_at(&targets, BRIDGE_PORT));
    assert!(is_configured(&targets, BASE_URL, true));

    for idx in [1usize, 2] {
        let msix_profile = &targets.third_party[idx].profile;
        assert!(
            msix_profile
                .to_string_lossy()
                .contains("Claude_pzs8sxrjxfjjc"),
            "expected MSIX profile path: {}",
            msix_profile.display()
        );
        assert_eq!(
            read(msix_profile)["inferenceGatewayBaseUrl"],
            json!(BASE_URL)
        );
    }

    sync_models(&targets, BRIDGE_PORT, &catalog()).expect("sync");
    for idx in [1usize, 2] {
        assert_eq!(
            read(&targets.third_party[idx].profile)["inferenceModels"]
                .as_array()
                .expect("models")
                .len(),
            3
        );
    }

    restore(&targets).expect("restore");
    assert!(!uses_bridge_at(&targets, BRIDGE_PORT));
    for path in &targets.normal_configs {
        assert_eq!(read(path)["deploymentMode"], json!("1p"));
    }
}

#[test]
fn utf8_bom_prefixed_existing_config_is_merged_and_written_without_bom() {
    let f = fixture();
    let targets = mac_targets(&f);
    let normal = &targets.normal_configs[0];
    std::fs::create_dir_all(normal.parent().unwrap()).expect("parent");
    let bom_config = [
        &[0xEF, 0xBB, 0xBF][..],
        br#"{"mcpServers":{"demo":{"command":"echo"}}}"#,
    ]
    .concat();
    std::fs::write(normal, bom_config).expect("write bom config");

    configure(&targets, BASE_URL, API_KEY, true, &catalog()).expect("configure");
    let raw = std::fs::read(normal).expect("read rewritten config");
    assert!(
        !raw.starts_with(&[0xEF, 0xBB, 0xBF]),
        "rewritten JSON must not carry a UTF-8 BOM"
    );
    let parsed = read(normal);
    assert_eq!(parsed["deploymentMode"], json!("3p"));
    assert_eq!(parsed["mcpServers"]["demo"]["command"], json!("echo"));
}
