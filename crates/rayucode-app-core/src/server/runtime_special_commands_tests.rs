use super::*;
#[test]
fn premium_modes_are_exact_and_invalid_input_never_defaults() {
    use crate::provider::copilot::PremiumMode;
    let parse = |args: &[String]| premium_arg(args, PremiumMode::Normal);
    assert_eq!(parse(&[]).unwrap(), None);
    assert_eq!(parse(&["status".into()]).unwrap(), None);
    assert_eq!(
        parse(&["normal".into()]).unwrap(),
        Some(PremiumMode::Normal)
    );
    assert_eq!(
        parse(&["one".into()]).unwrap(),
        Some(PremiumMode::OnePerSession)
    );
    assert_eq!(parse(&["zero".into()]).unwrap(), Some(PremiumMode::Zero));
    assert_eq!(
        premium_arg(&["toggle-one".into()], PremiumMode::OnePerSession).unwrap(),
        Some(PremiumMode::Normal)
    );
    assert_eq!(
        premium_arg(&["toggle-zero".into()], PremiumMode::Normal).unwrap(),
        Some(PremiumMode::Zero)
    );
    assert_eq!(
        premium_arg(&["toggle-zero".into()], PremiumMode::Zero).unwrap(),
        Some(PremiumMode::Normal)
    );
    assert!(parse(&["invalid".into()]).is_err());
    assert!(parse(&["zero".into(), "extra".into()]).is_err());
}
#[test]
fn logout_requires_explicit_supported_provider_and_confirmation() {
    let product = rayucode_core::product::Product::current();
    let (data, _) = logout(&[], product).unwrap();
    assert_eq!(data["confirmation_required"], true);
    let (data, message) = logout(&["openai".into()], product).unwrap();
    assert_eq!(data["confirmation_required"], true);
    assert!(message.contains("No credential was removed"));
    assert!(logout(&["openai".into(), "yes".into()], product).is_err());
    assert!(logout(&["invalid-provider".into(), "confirm".into()], product).is_err());
    assert!(logout(&["copilot".into(), "confirm".into()], product).is_err());
}

#[test]
fn remote_help_and_cloud_are_side_effect_free() {
    let (data, message) = remote(&["help".into()]).unwrap();
    assert_eq!(data["scope"], "runtime host");
    assert!(message.contains("No") || message.contains("no server"));
    assert!(remote(&["cloud".into()]).is_err());
    assert!(remote(&["on".into(), "extra".into()]).is_err());
    assert!(remote(&["revoke".into()]).is_err());
}

#[test]
fn read_only_commands_reject_mutation_arguments() {
    assert!(status_args(&[]).is_ok());
    assert!(status_args(&["status".into()]).is_ok());
    assert!(status_args(&["resume".into()]).is_err());
    assert!(status_args(&["delete".into()]).is_err());
}

#[test]
fn patch_toml_preserves_comments_and_unknown_keys() {
    let original = "\
# User header comment
custom_top_key = \"preserve-me\"

[features]
# Keep this comment
mermaid = true # inline note
memory = true

[custom_plugin]
endpoint = \"https://example.invalid\"
";
    let updated = patch_toml_key_preserving_comments(original, "features", "mermaid", "false");
    assert!(updated.contains("# User header comment"));
    assert!(updated.contains("custom_top_key = \"preserve-me\""));
    assert!(updated.contains("# Keep this comment"));
    assert!(updated.contains("mermaid = false # inline note"));
    assert!(updated.contains("[custom_plugin]\nendpoint = \"https://example.invalid\""));

    let added = patch_toml_key_preserving_comments(&updated, "tools", "codemode", "true");
    assert!(added.contains("[tools]\ncodemode = true"));
    assert!(added.contains("custom_top_key = \"preserve-me\""));
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn schedules_mcp_and_session_search_contracts_are_structured_and_safe() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let old = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", home.path());
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(value) = &self.0 {
                crate::env::set_var("RAYU_HOME", value);
            } else {
                crate::env::remove_var("RAYU_HOME");
            }
        }
    }
    let _restore = Restore(old);

    let ctx = LockFreeCommandContext {
        session_id: "sess-contract-test".into(),
        client_product: rayucode_core::product::Product::current(),
        working_dir: Some(home.path().to_path_buf()),
        registry: None,
        mcp_pool: None,
        sessions: None,
        provider_name: "test".into(),
        provider_model: "test-model".into(),
        provider_context_window: 128_000,
        provider_transport: None,
        route_counts: Some((1, 1)),
    };

    // 1. schedules create rejects u32 overflow instead of silently truncating.
    let overflow_payload = json!({
        "task": "overflow check",
        "wake_in_minutes": (u32::MAX as u64) + 10,
    })
    .to_string();
    assert!(
        schedules(&ctx, &["create".into(), overflow_payload])
            .await
            .is_err()
    );

    // 2. schedules create accepts UI JSON fields (title/prompt/schedule) and returns normalized fields.
    let ui_payload = json!({
        "title": "Nightly audit",
        "prompt": "Run cargo check",
        "schedule": "15",
    })
    .to_string();
    let (created, _) = schedules(&ctx, &["create".into(), ui_payload])
        .await
        .unwrap();
    assert_eq!(created["created"], true);
    let sched = &created["schedule"];
    assert_eq!(sched["title"], "Nightly audit");
    assert_eq!(sched["prompt"], "Run cargo check");
    assert!(sched["cron_summary"].as_str().is_some());
    assert!(sched["next_run"].as_str().is_some());
    assert!(sched["scheduled_for"].as_str().is_some());
    assert_eq!(sched["permission_mode"], "default");
    assert_eq!(sched["enabled"], true);

    // 2b. schedules create with cron in global scope defaults target to ambient + toggle/run/update/cancel work.
    let global_ctx = LockFreeCommandContext {
        session_id: String::new(),
        client_product: rayucode_core::product::Product::current(),
        working_dir: Some(home.path().to_path_buf()),
        registry: None,
        mcp_pool: None,
        sessions: None,
        provider_name: "test".into(),
        provider_model: "test-model".into(),
        provider_context_window: 128_000,
        provider_transport: None,
        route_counts: None,
    };
    let cron_payload = json!({
        "title": "Weekday standup",
        "prompt": "Summarize open PRs",
        "cron": "0 9 * * 1-5",
        "permission_mode": "auto-edit",
    })
    .to_string();
    let (cron_created, _) = schedules(&global_ctx, &["create".into(), cron_payload])
        .await
        .unwrap();
    let cron_id = cron_created["id"].as_str().unwrap().to_string();
    assert_eq!(cron_created["schedule"]["target"]["kind"], "standalone");
    assert_eq!(
        cron_created["schedule"]["cron_summary"],
        "Weekdays at 09:00 UTC"
    );
    assert_eq!(cron_created["schedule"]["permission_mode"], "auto-edit");
    let (toggled_off, _) = schedules(
        &global_ctx,
        &["toggle".into(), cron_id.clone(), "off".into()],
    )
    .await
    .unwrap();
    assert_eq!(toggled_off["enabled"], false);
    let (triggered, _) = schedules(&global_ctx, &["run".into(), cron_id.clone()])
        .await
        .unwrap();
    assert_eq!(triggered["triggered"], true);
    assert_eq!(triggered["schedule"]["enabled"], true);
    let (tg_status, _) = telegram(
        &["status".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert!(tg_status.get("bridge_running").is_some());
    let _ = schedules(&global_ctx, &["cancel".into(), cron_id])
        .await
        .unwrap();

    // 3. mcp list includes explicit `status` ("disabled" vs "disconnected").
    let mcp_path = home.path().join("mcp.json");
    std::fs::write(
        &mcp_path,
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "disabled_srv": { "command": "echo", "args": ["a"], "disabled": true },
                "idle_srv": { "command": "echo", "args": ["b"] }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let (mcp_data, _) = mcp(&ctx, &["list".into()]).await.unwrap();
    let servers = mcp_data["servers"].as_array().unwrap();
    let disabled_srv = servers.iter().find(|s| s["id"] == "disabled_srv").unwrap();
    let idle_srv = servers.iter().find(|s| s["id"] == "idle_srv").unwrap();
    assert_eq!(disabled_srv["status"], "disabled");
    assert_eq!(idle_srv["status"], "disconnected");

    // 4. session_search returns structured `matches` and `results` arrays (not null).
    let (search_data, _) = session_search(
        &ctx,
        &[
            "distinctive_token_999".into(),
            "--scope".into(),
            "rayu".into(),
        ],
    )
    .await
    .unwrap();
    assert!(search_data["matches"].is_array());
    assert!(search_data["results"].is_array());
    assert_eq!(search_data["count"], 0);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn logout_rayu_confirm_removes_session_env_key_and_caches() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let keys = [
        "RAYU_AUTH_CONFIG_DIR",
        "RAYU_HOME",
        "RAYU_CONFIG_DIR",
        "RAYU_API_KEY",
    ];
    let saved: Vec<(&str, Option<std::ffi::OsString>)> = keys
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(val) => crate::env::set_var(key, val),
                    None => crate::env::remove_var(key),
                }
            }
        }
    }
    let _restore = RestoreEnv(saved);
    for key in keys {
        crate::env::remove_var(key);
    }
    crate::env::set_var("RAYU_AUTH_CONFIG_DIR", temp.path());
    crate::env::set_var("RAYU_HOME", temp.path());

    let session = crate::rayu::RayuSession {
        access_token: "test-access-token".into(),
        refresh_token: "test-refresh-token".into(),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        user: crate::rayu::RayuSessionUser {
            id: 7,
            email: Some("dev@example.invalid".into()),
            display_name: Some("Rayu Tester".into()),
            avatar_url: Some("https://example.invalid/avatar.png".into()),
            role: "user".into(),
        },
    };
    crate::rayu::write_session(&session).unwrap();
    let env_path = crate::rayu::save_api_key("rayu_sk_live_logout_test_key").unwrap();
    std::fs::write(temp.path().join("rayu-apikey-state.json"), "{}").unwrap();
    std::fs::write(temp.path().join("rayu-entitlements.json"), "{}").unwrap();
    std::fs::write(temp.path().join("rayu-feature-usage.json"), "{}").unwrap();
    let cache_dir = temp.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let rayu_cache = cache_dir.join("rayu_models_0123456789abcdef.json");
    let other_cache = cache_dir.join("openrouter_models.json");
    std::fs::write(&rayu_cache, "{}").unwrap();
    std::fs::write(&other_cache, "{}").unwrap();

    let product = rayucode_core::product::Product::current();
    let (prompt_data, prompt_msg) = logout(&["rayu".into()], product).unwrap();
    assert_eq!(prompt_data["confirmation_required"], true);
    assert_eq!(prompt_data["provider"], "rayu");
    assert!(prompt_msg.contains("No credential was removed"));
    assert!(temp.path().join("rayu-auth.json").exists());

    let ctx = LockFreeCommandContext {
        session_id: "sess-rayu-logout".into(),
        client_product: product,
        working_dir: Some(temp.path().to_path_buf()),
        registry: None,
        mcp_pool: None,
        sessions: None,
        provider_name: "rayu".into(),
        provider_model: "test-model".into(),
        provider_context_window: 128_000,
        provider_transport: None,
        route_counts: None,
    };
    let (data, _) = try_execute_lock_free(
        &ctx,
        RuntimeCommand::Logout,
        &["rayu".into(), "confirm".into()],
    )
    .await
    .expect("logout is lock-free")
    .unwrap();

    assert_eq!(data["provider"], "rayu");
    assert_eq!(data["cleared"], true);
    assert_eq!(data["removed_oauth_accounts"], 1);
    assert_eq!(data["saved_api_key_cleared"], true);
    assert_eq!(data["errors"].as_array().map(Vec::len), Some(0));
    assert!(!temp.path().join("rayu-auth.json").exists());
    assert!(!temp.path().join("rayu-apikey-state.json").exists());
    assert!(!temp.path().join("rayu-entitlements.json").exists());
    assert!(!temp.path().join("rayu-feature-usage.json").exists());
    assert!(!rayu_cache.exists());
    assert!(other_cache.exists());
    assert!(
        !env_path.exists()
            || !std::fs::read_to_string(&env_path)
                .unwrap()
                .contains("RAYU_API_KEY=")
    );
    assert!(crate::rayu::read_session().is_none());
    assert!(!crate::rayu::has_api_key());

    // Second logout when already signed out succeeds cleanly without errors.
    let (second_data, _) = logout(&["rayu".into(), "confirm".into()], product).unwrap();
    assert_eq!(second_data["provider"], "rayu");
    assert_eq!(second_data["cleared"], true);
    assert_eq!(second_data["removed_oauth_accounts"], 0);
    assert_eq!(second_data["saved_api_key_cleared"], false);
    assert_eq!(second_data["errors"].as_array().map(Vec::len), Some(0));

    // `/logout rayu-api` requires confirmation and clears ONLY the saved API key,
    // leaving a separate OAuth session untouched.
    crate::rayu::write_session(&session).unwrap();
    let env_path = crate::rayu::save_api_key("rayu_sk_live_api_only_logout").unwrap();
    std::fs::write(temp.path().join("rayu-apikey-state.json"), "{}").unwrap();

    let (api_prompt, api_prompt_msg) = logout(&["rayu-api".into()], product).unwrap();
    assert_eq!(api_prompt["confirmation_required"], true);
    assert_eq!(api_prompt["provider"], "rayu-api");
    assert!(api_prompt_msg.contains("/logout rayu-api confirm"));
    assert!(crate::rayu::has_saved_api_key());

    let (api_cleared, _) = logout(&["rayu-api".into(), "confirm".into()], product).unwrap();
    assert_eq!(api_cleared["provider"], "rayu-api");
    assert_eq!(api_cleared["cleared"], true);
    assert_eq!(api_cleared["removed_oauth_accounts"], 0);
    assert_eq!(api_cleared["saved_api_key_cleared"], true);
    assert!(!crate::rayu::has_saved_api_key());
    assert!(!temp.path().join("rayu-apikey-state.json").exists());
    assert!(
        !env_path.exists()
            || !std::fs::read_to_string(&env_path)
                .unwrap()
                .contains("RAYU_API_KEY=")
    );
    assert!(crate::rayu::has_usable_session());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn telegram_runtime_subcommands_select_session_qr_and_local_disconnect() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("RAYU_HOME");
    crate::env::set_var("RAYU_HOME", temp.path());
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => crate::env::set_var("RAYU_HOME", v),
                None => crate::env::remove_var("RAYU_HOME"),
            }
        }
    }
    let _restore = Restore(old_home);

    // 1. Real QR SVG generator produces valid non-empty ISO matrix + path.
    let (qr_size, qr_path) =
        crate::telegram_remote::qr_svg_path("https://t.me/RayuCodeBot?start=abc123")
            .expect("valid qr");
    assert!(qr_size >= 25);
    assert!(qr_path.starts_with('M'));
    assert!(qr_path.contains("v1h-"));

    // 2. Unconfigured status reports configured=false and auth_path.
    let (unlinked, _) = telegram(
        &["status".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(unlinked["linked"], false);
    assert_eq!(unlinked["configured"], false);
    assert!(unlinked["auth_path"].as_str().is_some());

    // Pairing must fail closed when no telegram_bridge is spawned/active.
    assert!(
        telegram(
            &["link_hosted".into()],
            None,
            rayucode_core::product::Product::Desktop,
        )
        .await
        .is_err()
    );

    // 3. Persist a BotFather link and verify status + select_session + disconnect local_only.
    let mut link = crate::telegram_remote::Link::new(
        "fixture_rayu_bot".into(),
        rayucode_base::telegram::remote::Mode::BotFather {
            token: "123456:abcdefghijklmnopqrstuvwxyz".into(),
            bot_id: 123456,
        },
    );
    link.owner = Some(987654321);
    link.pending_until = None;
    assert!(crate::telegram_remote::replace(None, Some(&link)).unwrap());

    let (linked_status, _) = telegram(
        &["status".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(linked_status["linked"], true);
    assert_eq!(linked_status["configured"], true);
    assert_eq!(linked_status["mode"], "botfather");
    assert_eq!(linked_status["username"], "fixture_rayu_bot");
    assert_eq!(linked_status["owner_chat_id"], 987654321);
    assert_eq!(linked_status["generation"], link.generation.to_string());

    let (sessions_data, _) = telegram(
        &["sessions".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert!(sessions_data["sessions"].is_array());

    let (selected, _) = telegram(
        &["select_session".into(), "ses_alpha_42".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(selected["ok"], true);
    assert_eq!(selected["selected_session"], "ses_alpha_42");

    let (after_select, _) = telegram(
        &["status".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(after_select["selected_session"], "ses_alpha_42");

    // Reject invalid session id traversal.
    assert!(
        telegram(
            &["select_session".into(), "../bad".into()],
            None,
            rayucode_core::product::Product::Cli,
        )
        .await
        .is_err()
    );

    // Local-only disconnect removes local file cleanly without network calls.
    let (disc, _) = telegram(
        &["disconnect".into(), "local_only".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(disc["disconnected"], true);
    assert_eq!(disc["local_only"], true);
    let (final_status, _) = telegram(
        &["status".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(final_status["configured"], false);
    assert_eq!(final_status["linked"], false);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn telegram_status_decouples_expired_from_bridge_running_and_sync_adopts_hosted_link() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let body = if first.starts_with("GET /telegram/link") {
                    r#"{"linked":true,"chatId":424242,"botUsername":"rayu_clawbot"}"#
                } else if first.starts_with("GET /telegram/bot") {
                    r#"{"configured":true,"username":"rayu_clawbot"}"#
                } else {
                    r#"{"message":"not found"}"#
                };
                let status = if first.starts_with("GET /telegram/") {
                    200
                } else {
                    404
                };
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("RAYU_HOME");
    let old_auth = std::env::var_os("RAYU_AUTH_CONFIG_DIR");
    let old_api = std::env::var_os("RAYU_API_URL");
    crate::env::set_var("RAYU_HOME", temp.path());
    crate::env::set_var("RAYU_AUTH_CONFIG_DIR", temp.path());
    crate::env::set_var("RAYU_API_URL", format!("http://{addr}"));
    crate::server::telegram_bridge::mark_bridge_spawned();
    struct Restore {
        home: Option<std::ffi::OsString>,
        auth: Option<std::ffi::OsString>,
        api: Option<std::ffi::OsString>,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::server::telegram_bridge::clear_bridge_spawned();
            for (k, v) in [
                ("RAYU_HOME", &self.home),
                ("RAYU_AUTH_CONFIG_DIR", &self.auth),
                ("RAYU_API_URL", &self.api),
            ] {
                match v {
                    Some(val) => crate::env::set_var(k, val),
                    None => crate::env::remove_var(k),
                }
            }
        }
    }
    let _restore = Restore {
        home: old_home,
        auth: old_auth,
        api: old_api,
    };

    // 1. Expired BotFather pairing must still report bridge_running=true (not false).
    let mut expired_bot = crate::telegram_remote::Link::new(
        "fixture_bot".into(),
        rayucode_base::telegram::remote::Mode::BotFather {
            token: "123456:abcdefghijklmnopqrstuvwxyz".into(),
            bot_id: 123456,
        },
    );
    expired_bot.pending_until = Some(1);
    assert!(crate::telegram_remote::replace(None, Some(&expired_bot)).unwrap());
    let (exp_status, _) = telegram(
        &["status".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(exp_status["expired"], true);
    assert_eq!(exp_status["bridge_running"], true);
    assert!(
        exp_status["bridge_warning"]
            .as_str()
            .is_some_and(|w| w.contains("expired"))
    );
    assert!(crate::telegram_remote::replace(Some(expired_bot.generation), None).unwrap());

    // 2. Signed-in hosted user with no local file: `telegram sync` adopts backend link.
    let session = crate::rayu::RayuSession {
        access_token: "tok-sync".into(),
        refresh_token: "ref-sync".into(),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        user: crate::rayu::RayuSessionUser {
            id: 77,
            email: Some("sync@example.invalid".into()),
            display_name: None,
            avatar_url: None,
            role: "user".into(),
        },
    };
    crate::rayu::write_session_for(rayucode_core::product::Product::Cli, &session).unwrap();

    let (synced, _) = telegram(&["sync".into()], None, rayucode_core::product::Product::Cli)
        .await
        .unwrap();
    assert_eq!(synced["linked"], true);
    assert_eq!(synced["changed"], true);
    assert_eq!(synced["owner_chat_id"], 424242);
    assert_eq!(synced["username"], "rayu_clawbot");

    // 3. `telegram link_hosted` adopts already-linked account cleanly without error.
    let (linked_again, _) = telegram(
        &["link_hosted".into()],
        None,
        rayucode_core::product::Product::Cli,
    )
    .await
    .unwrap();
    assert_eq!(linked_again["linked"], true);
    assert_eq!(linked_again["already_linked"], true);
    assert_eq!(linked_again["owner_chat_id"], 424242);
}
