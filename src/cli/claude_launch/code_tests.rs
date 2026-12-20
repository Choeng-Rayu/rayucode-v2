use super::*;

fn row(id: &str, input: Option<u64>, out: Option<u64>) -> BridgeModel {
    BridgeModel {
        id: id.to_string(),
        display_name: None,
        max_input_tokens: input,
        max_tokens: out,
    }
}

fn catalog() -> BridgeModels {
    BridgeModels {
        data: vec![
            row("rayu-sonnet-4-6", Some(200_000), Some(64_000)),
            row("rayu-opus-4-6", Some(200_000), Some(32_000)),
            row("rayu-haiku-4-6", Some(100_000), Some(8_000)),
        ],
        rayu_default_model: Some("rayu-sonnet-4-6".to_string()),
        rayu_default_subagent_model: None,
        rayu_tiers: BridgeTiers {
            opus: Some("rayu-opus-4-6".to_string()),
            sonnet: Some("rayu-sonnet-4-6".to_string()),
            haiku: Some("rayu-haiku-4-6".to_string()),
        },
    }
}

fn env_map(pairs: &[(String, String)]) -> std::collections::HashMap<String, String> {
    pairs.iter().cloned().collect()
}

fn no_overrides(_: &str) -> Option<String> {
    None
}

#[test]
fn env_pins_the_bridge_and_clears_competing_providers() {
    let models = catalog();
    let limits = models.get("rayu-sonnet-4-6");
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok-123",
        "rayu-sonnet-4-6",
        limits,
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));

    assert_eq!(
        env["ANTHROPIC_BASE_URL"],
        "http://127.0.0.1:7644".to_string()
    );
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "tok-123".to_string());
    assert_eq!(env["ANTHROPIC_API_KEY"], "");
    assert_eq!(env["CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST"], "1");
    for key in [
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_USE_ANTHROPIC_AWS",
        "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
        "CLAUDE_CODE_USE_MANTLE",
        "CLAUDE_CODE_USE_GATEWAY",
    ] {
        assert_eq!(env[key], "", "{key} must be cleared");
    }
    // Explicitly forbidden: these would disable telemetry/auto-update for
    // every Claude Code run, not only this one.
    assert!(!env.contains_key("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"));
    assert!(!env.contains_key("DISABLE_TELEMETRY"));
}

#[test]
fn env_routes_each_tier_to_its_catalog_model() {
    let models = catalog();
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "rayu-opus-4-6");
    assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "rayu-sonnet-4-6");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "rayu-haiku-4-6");
    assert_eq!(env["CLAUDE_CODE_SUBAGENT_MODEL"], "rayu-sonnet-4-6");
    assert_eq!(env["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
}

#[test]
fn env_passes_worker_default_to_subagent_setting_without_changing_main_aliases() {
    let mut models = catalog();
    models.rayu_default_subagent_model = Some("rayu-haiku-4-6".to_string());
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));
    // Distinct external family aliases stay untouched.
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "rayu-opus-4-6");
    assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "rayu-sonnet-4-6");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "rayu-haiku-4-6");
    // Dedicated subagent setting receives the eligible Rayu worker default.
    assert_eq!(env["CLAUDE_CODE_SUBAGENT_MODEL"], "rayu-haiku-4-6");
}

#[test]
fn env_does_not_map_main_aliases_to_worker_default_when_compat_tiers_collapse() {
    let models = BridgeModels {
        data: vec![
            row("rayu-opus-4-6", Some(200_000), Some(32_000)),
            row("rayu-worker-b", Some(128_000), Some(16_000)),
        ],
        rayu_default_model: Some("rayu-opus-4-6".to_string()),
        rayu_default_subagent_model: Some("rayu-worker-b".to_string()),
        rayu_tiers: BridgeTiers {
            opus: Some("rayu-worker-b".to_string()),
            sonnet: Some("rayu-worker-b".to_string()),
            haiku: Some("rayu-worker-b".to_string()),
        },
    };
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-opus-4-6",
        models.get("rayu-opus-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "rayu-opus-4-6");
    assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "rayu-opus-4-6");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "rayu-opus-4-6");
    assert_eq!(env["CLAUDE_CODE_SUBAGENT_MODEL"], "rayu-worker-b");
}

#[test]
fn env_respects_explicit_user_subagent_env_and_rayucode_worker_choice() {
    let mut models = catalog();
    models.rayu_default_subagent_model = Some("rayu-haiku-4-6".to_string());

    // 1. Existing CLAUDE_CODE_SUBAGENT_MODEL env var is never overwritten.
    let env_with_user_env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        Some("rayu:rayu-opus-4-6"),
        &models.data,
        |key| (key == "CLAUDE_CODE_SUBAGENT_MODEL").then(|| "user-explicit-subagent".to_string()),
    ));
    assert!(!env_with_user_env.contains_key("CLAUDE_CODE_SUBAGENT_MODEL"));

    // 2. Explicit user RayuCode worker pin beats admin default.
    let env_with_pin = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        Some("rayu:rayu-opus-4-6"),
        &models.data,
        no_overrides,
    ));
    assert_eq!(env_with_pin["CLAUDE_CODE_SUBAGENT_MODEL"], "rayu-opus-4-6");

    // 3. Explicit user `inherit` beats admin default and follows the selected main model.
    let env_with_inherit = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        Some("inherit"),
        &models.data,
        no_overrides,
    ));
    assert_eq!(
        env_with_inherit["CLAUDE_CODE_SUBAGENT_MODEL"],
        "rayu-sonnet-4-6"
    );

    // 4. Ineligible/missing worker default falls back cleanly to selected main model.
    let env_ineligible = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        Some("rayu-locked-worker"),
        None,
        &models.data,
        no_overrides,
    ));
    assert_eq!(
        env_ineligible["CLAUDE_CODE_SUBAGENT_MODEL"],
        "rayu-sonnet-4-6"
    );

    // 5. Global agent profiles (`profile:<name>` or bare profile name), mixed-case
    //    `Rayu:` prefix, and clear sentinels resolve properly for Claude Code.
    let profiles = vec![crate::config::AgentProfile {
        name: "coder".to_string(),
        model: "Rayu:rayu-opus-4-6".to_string(),
        description: "Deep coding worker".to_string(),
        effort: Some("high".to_string()),
    }];
    let from_prefixed_profile =
        super::resolve_configured_claude_subagent_model(Some("profile:coder"), &profiles);
    let env_from_profile = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        from_prefixed_profile.as_deref(),
        &models.data,
        no_overrides,
    ));
    assert_eq!(
        env_from_profile["CLAUDE_CODE_SUBAGENT_MODEL"],
        "rayu-opus-4-6"
    );

    let from_clear_sentinel =
        super::resolve_configured_claude_subagent_model(Some("default"), &profiles);
    assert_eq!(from_clear_sentinel, None);
    let env_from_clear = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        Some("default"),
        &models.data,
        no_overrides,
    ));
    assert_eq!(
        env_from_clear["CLAUDE_CODE_SUBAGENT_MODEL"],
        "rayu-haiku-4-6"
    );
}

#[test]
fn env_falls_back_to_the_selected_model_when_a_tier_is_absent_or_unknown() {
    let models = BridgeModels {
        data: vec![row("rayu-sonnet-4-6", Some(200_000), Some(64_000))],
        rayu_default_model: Some("rayu-sonnet-4-6".to_string()),
        rayu_default_subagent_model: None,
        rayu_tiers: BridgeTiers {
            opus: None,
            // Not in `data`, so Claude Code would 404 on it.
            sonnet: Some("rayu-retired-model".to_string()),
            haiku: None,
        },
    };
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        models.get("rayu-sonnet-4-6"),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));
    for key in [
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    ] {
        assert_eq!(env[key], "rayu-sonnet-4-6", "{key}");
    }
}

#[test]
fn env_carries_context_and_caps_output_and_autocompact() {
    let models = catalog();
    let limits = models.get("rayu-sonnet-4-6").expect("row");
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        Some(limits),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));
    assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "200000");
    assert_eq!(env["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "64000");
    assert_eq!(env["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "200000");
}

#[test]
fn env_clamps_huge_output_and_omits_small_autocompact() {
    let limits = BridgeModels {
        data: vec![row("big", Some(90_000), Some(500_000))],
        ..Default::default()
    };
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "big",
        limits.get("big"),
        &BridgeTiers::default(),
        None,
        None,
        &limits.data,
        no_overrides,
    ));
    assert_eq!(env["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "128000");
    // 90k is below the 100k floor: leave compaction to the user.
    assert!(!env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
    assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "90000");
}

#[test]
fn env_preserves_user_overrides() {
    let models = catalog();
    let limits = models.get("rayu-sonnet-4-6").expect("row");
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-sonnet-4-6",
        Some(limits),
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        |key| match key {
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS" => Some("4096".to_string()),
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW" => Some("150000".to_string()),
            "CLAUDE_CODE_AUTO_MODE_SERVER" => Some("1".to_string()),
            _ => None,
        },
    ));
    assert!(!env.contains_key("CLAUDE_CODE_MAX_OUTPUT_TOKENS"));
    assert!(!env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
    assert!(!env.contains_key("CLAUDE_CODE_AUTO_MODE_SERVER"));
}

#[test]
fn env_omits_limits_when_the_row_is_unknown() {
    let models = catalog();
    let env = env_map(&claude_env(
        "http://127.0.0.1:7644",
        "tok",
        "rayu-unknown",
        None,
        &models.rayu_tiers,
        models.rayu_default_subagent_model.as_deref(),
        None,
        &models.data,
        no_overrides,
    ));
    assert!(!env.contains_key("CLAUDE_CODE_MAX_CONTEXT_TOKENS"));
    assert!(!env.contains_key("CLAUDE_CODE_MAX_OUTPUT_TOKENS"));
    assert!(!env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
}

#[test]
fn passthrough_model_reads_both_forms_and_stops_at_double_dash() {
    let owned = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    assert_eq!(
        passthrough_model(&owned(&["--verbose", "--model", "opus"])),
        Some("opus".to_string())
    );
    assert_eq!(
        passthrough_model(&owned(&["--model=haiku"])),
        Some("haiku".to_string())
    );
    assert_eq!(passthrough_model(&owned(&["--", "--model", "opus"])), None);
    assert_eq!(passthrough_model(&owned(&["--model"])), None);
    assert_eq!(passthrough_model(&owned(&[])), None);
}

#[test]
fn limits_follow_the_passthrough_model_and_resolve_aliases() {
    let models = catalog();
    let owned = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();

    // Nothing passed through: the launcher's own choice applies.
    let limits = limits_for("rayu-sonnet-4-6", &[], &models.data).expect("selected row");
    assert_eq!(limits.id, "rayu-sonnet-4-6");

    // An alias means "the launcher's model", not a catalog id.
    let limits = limits_for(
        "rayu-sonnet-4-6",
        &owned(&["--model", "opus"]),
        &models.data,
    )
    .expect("alias row");
    assert_eq!(limits.id, "rayu-sonnet-4-6");

    // A concrete other id takes its own limits.
    let limits = limits_for(
        "rayu-sonnet-4-6",
        &owned(&["--model=rayu-opus-4-6"]),
        &models.data,
    )
    .expect("opus row");
    assert_eq!(limits.max_tokens, Some(32_000));

    // Unknown ids get no limits rather than borrowed ones.
    assert!(
        limits_for(
            "rayu-sonnet-4-6",
            &owned(&["--model", "gpt-5"]),
            &models.data
        )
        .is_none()
    );
}

#[test]
fn model_resolution_prefers_flag_then_saved_then_default() {
    let models = catalog();
    assert_eq!(
        resolve_model(
            Some("rayu-opus-4-6"),
            Some("rayu-haiku-4-6"),
            &models,
            false
        )
        .unwrap(),
        ModelChoice {
            id: "rayu-opus-4-6".to_string(),
            announce: false
        }
    );
    assert_eq!(
        resolve_model(None, Some("rayu-haiku-4-6"), &models, false).unwrap(),
        ModelChoice {
            id: "rayu-haiku-4-6".to_string(),
            announce: false
        }
    );
    // A saved choice the catalog no longer lists is ignored.
    assert_eq!(
        resolve_model(None, Some("rayu-retired"), &models, true).unwrap(),
        ModelChoice {
            id: "rayu-sonnet-4-6".to_string(),
            announce: true
        }
    );
}

#[test]
fn model_resolution_falls_back_to_first_row_without_a_catalog_default() {
    let mut models = catalog();
    models.rayu_default_model = None;
    let choice = resolve_model(None, None, &models, true).unwrap();
    assert_eq!(choice.id, "rayu-sonnet-4-6");
    assert!(choice.announce);
}

#[test]
fn model_resolution_rejects_unknown_ids_and_headless_guesses() {
    let models = catalog();
    let error = resolve_model(Some("gpt-5"), None, &models, true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("rayu-sonnet-4-6"), "{error}");

    let error = resolve_model(None, None, &models, false)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "headless launch requires --model <id>");
}

#[test]
fn model_resolution_accepts_the_rayu_prefix() {
    let models = catalog();
    let choice = resolve_model(Some("rayu:rayu-opus-4-6"), None, &models, false).unwrap();
    assert_eq!(choice.id, "rayu-opus-4-6");
}

#[test]
fn claude_args_put_the_selected_model_first() {
    let argv = claude_args(
        "rayu-sonnet-4-6",
        &["--verbose".to_string(), "--resume".to_string()],
    );
    assert_eq!(
        argv,
        vec![
            "--model".to_string(),
            "rayu-sonnet-4-6".to_string(),
            "--verbose".to_string(),
            "--resume".to_string()
        ]
    );
}

/// A fake `claude` that reports a version, so no real binary is needed.
#[cfg(unix)]
fn fake_claude(dir: &Path, version_line: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let script = dir.join("claude");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ncase \"$1\" in --version) echo '{version_line}';; esac\nexit 0\n"),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
#[test]
fn picker_settings_land_right_after_the_model_flag() {
    let models = catalog();
    let dir = std::env::temp_dir().join(format!("rayu-claude-apply-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let claude = fake_claude(&dir, "2.1.345 (Claude Code)");
    let settings = dir.join("claude-code-settings.json");

    let mut argv = claude_args("rayu-sonnet-4-6", &["msg".to_string()]);
    let installed = apply_model_picker(
        &claude,
        &settings,
        &models,
        "rayu-sonnet-4-6",
        &["msg".to_string()],
        &mut argv,
    );
    assert_eq!(installed, PickerInstall::WithPerModelWindows);
    assert_eq!(
        argv,
        vec![
            "--model".to_string(),
            "rayu-sonnet-4-6".to_string(),
            "--settings".to_string(),
            settings.display().to_string(),
            "msg".to_string()
        ]
    );
    assert!(settings.is_file());

    // The user's own --settings suppresses ours entirely.
    let mut argv = claude_args("rayu-sonnet-4-6", &[]);
    let extra = vec!["--settings".to_string(), "mine.json".to_string()];
    assert_eq!(
        apply_model_picker(
            &claude,
            &settings,
            &models,
            "rayu-sonnet-4-6",
            &extra,
            &mut argv
        ),
        PickerInstall::NotInstalled
    );
    assert_eq!(
        argv,
        vec!["--model".to_string(), "rayu-sonnet-4-6".to_string()]
    );

    // An older binary gets no settings and no flag.
    let old = fake_claude(&dir.join("old"), "2.1.200 (Claude Code)");
    let mut argv = claude_args("rayu-sonnet-4-6", &[]);
    assert_eq!(
        apply_model_picker(&old, &settings, &models, "rayu-sonnet-4-6", &[], &mut argv),
        PickerInstall::NotInstalled
    );
    assert_eq!(argv.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saved_model_round_trips_and_ignores_corrupt_state() {
    let dir = std::env::temp_dir().join(format!("rayu-claude-launch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("claude-launch.json");

    assert_eq!(load_saved_model(&path), None);
    save_model(&path, "rayu-opus-4-6").unwrap();
    assert_eq!(load_saved_model(&path), Some("rayu-opus-4-6".to_string()));

    std::fs::write(&path, "not json").unwrap();
    assert_eq!(load_saved_model(&path), None);

    std::fs::write(&path, r#"{"claude_code_model":"   "}"#).unwrap();
    assert_eq!(load_saved_model(&path), None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn finds_claude_on_path_then_in_the_installer_locations() {
    let dir = std::env::temp_dir().join(format!("rayu-claude-find-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path_dir = dir.join("path-bin");
    let home = dir.join("home");
    std::fs::create_dir_all(&path_dir).unwrap();
    std::fs::create_dir_all(home.join(".claude/local")).unwrap();
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();

    let bin_name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let on_path = path_dir.join(bin_name);
    std::fs::write(&on_path, "#!/bin/sh\n").unwrap();

    // PATH wins.
    let found = find_claude_with(|key| match key {
        "PATH" => Some(path_dir.display().to_string()),
        "HOME" => Some(home.display().to_string()),
        _ => None,
    });
    assert_eq!(found.as_deref(), Some(on_path.as_path()));

    // Empty PATH: fall through to ~/.claude/local before ~/.local/bin.
    let claude_local = home.join(".claude/local").join(bin_name);
    std::fs::write(&claude_local, "#!/bin/sh\n").unwrap();
    let found = find_claude_with(|key| match key {
        "PATH" => Some(dir.join("empty").display().to_string()),
        "HOME" => Some(home.display().to_string()),
        _ => None,
    });
    assert_eq!(found.as_deref(), Some(claude_local.as_path()));

    // Nothing anywhere.
    let found = find_claude_with(|key| match key {
        "PATH" => Some(dir.join("empty").display().to_string()),
        "HOME" => Some(dir.join("no-home").display().to_string()),
        _ => None,
    });
    assert!(found.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

/// Run a freshly written script, retrying `ETXTBSY`.
///
/// libtest runs these in parallel, so another test's `Command::spawn` fork can
/// inherit this thread's script file descriptor while it is still open for
/// writing, and the exec then fails with "Text file busy". That window is
/// microseconds and only exists in this test harness, not in the launch path.
#[cfg(unix)]
fn run_retrying_etxtbsy(mut run: impl FnMut() -> Result<ExitStatus>) -> Result<ExitStatus> {
    for _ in 0..50 {
        match run() {
            Err(error)
                if error
                    .root_cause()
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.raw_os_error() == Some(libc::ETXTBSY)) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => return other,
        }
    }
    run()
}

#[cfg(unix)]
#[test]
fn exec_claude_passes_env_and_argv_to_the_child() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("rayu-claude-exec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let script = dir.join("claude");
    let dump = dir.join("dump.txt");
    let body = format!(
        "#!/bin/sh\n{{ printf '%s\\n' \"$@\"; env | grep '^ANTHROPIC_' | sort; }} > '{}'\n",
        dump.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let argv = vec!["--model".to_string(), "rayu-sonnet-4-6".to_string()];
    let env = vec![
        (
            "ANTHROPIC_BASE_URL".to_string(),
            "http://127.0.0.1:7644".to_string(),
        ),
        ("ANTHROPIC_AUTH_TOKEN".to_string(), "tok-abc".to_string()),
    ];
    let status =
        run_retrying_etxtbsy(|| exec_claude(&script, &argv, &env)).expect("child should run");
    assert!(status.success(), "fake claude failed: {status}");

    let dumped = std::fs::read_to_string(&dump).unwrap();
    assert!(dumped.contains("--model"), "{dumped}");
    assert!(dumped.contains("rayu-sonnet-4-6"), "{dumped}");
    assert!(
        dumped.contains("ANTHROPIC_BASE_URL=http://127.0.0.1:7644"),
        "{dumped}"
    );
    assert!(dumped.contains("ANTHROPIC_AUTH_TOKEN=tok-abc"), "{dumped}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn exec_claude_propagates_a_non_zero_status() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("rayu-claude-exit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let script = dir.join("claude");
    std::fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let status = exec_claude(&script, &[], &[]).expect("child should run");
    assert_eq!(status.code(), Some(7));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn windows_path_lookup_resolves_exe_and_rejects_extensionless_posix_shims() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let user_profile = dir.path().join("Users").join("Alice");
    let npm = dir.path().join("AppData").join("Roaming").join("npm");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&user_profile).unwrap();
    std::fs::create_dir_all(&npm).unwrap();

    // `powershell.exe` must resolve when searching for `"powershell"` on Windows.
    std::fs::write(bin.join("powershell.exe"), b"").unwrap();
    assert!(find_in_path_for(true, "powershell", bin.as_os_str()));
    assert!(!find_in_path_for(true, "pwsh", bin.as_os_str()));

    // Extensionless POSIX shim on PATH must be skipped on Windows in favor of
    // `%APPDATA%\npm\claude.cmd`, and USERPROFILE must win over Git Bash HOME.
    std::fs::write(bin.join("claude"), b"#!/bin/sh\n").unwrap();
    let npm_cmd = npm.join("claude.cmd");
    std::fs::write(&npm_cmd, b"@echo off\r\n").unwrap();

    let found = find_claude_for(true, |key| match key {
        "PATH" => Some(bin.to_string_lossy().into_owned()),
        "HOME" => Some("/c/Users/Alice".to_string()),
        "USERPROFILE" => Some(user_profile.to_string_lossy().into_owned()),
        "APPDATA" => Some(
            dir.path()
                .join("AppData")
                .join("Roaming")
                .to_string_lossy()
                .into_owned(),
        ),
        _ => None,
    });
    assert_eq!(found, Some(npm_cmd));
}
