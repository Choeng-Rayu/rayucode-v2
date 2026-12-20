use super::*;

#[tokio::test]
async fn activate_api_key_clears_prior_oauth_session_caches_and_updates_env_var() {
    let env = RayuTestEnv::new();
    write_stored_session(&env, future_ms());
    assert!(has_usable_session());
    assert_eq!(gateway_credential().await.as_deref(), Some("access-fresh"));

    // Seed stale account caches + a pre-existing env RAYU_API_KEY that would otherwise shadow.
    std::fs::write(env.path().join("rayu-entitlements.json"), "{}").unwrap();
    std::fs::write(env.path().join("rayu-feature-usage.json"), "{}").unwrap();
    let cache_dir = env.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let model_cache = cache_dir.join("rayu_models_old_oauth.json");
    std::fs::write(&model_cache, "{}").unwrap();
    crate::env::set_var(RAYU_API_KEY_ENV, "rayu_sk_live_stale_env_key");

    let new_key = "rayu_sk_live_fresh_activated_key";
    let env_path = activate_api_key(new_key).unwrap();
    assert!(env_path.exists());
    assert!(!has_usable_session());
    assert!(read_session().is_none());
    assert!(!env.path().join("rayu-entitlements.json").exists());
    assert!(!env.path().join("rayu-feature-usage.json").exists());
    assert!(!model_cache.exists());
    assert_eq!(configured_api_key().as_deref(), Some(new_key));
    assert_eq!(gateway_credential().await.as_deref(), Some(new_key));
    assert!(has_saved_api_key());
    assert!(has_env_api_key());

    drop(env);
}

#[tokio::test]
async fn logout_api_key_clears_saved_key_without_removing_oauth_session() {
    let env = RayuTestEnv::new();
    write_stored_session(&env, future_ms());
    let env_path = save_api_key("rayu_sk_live_only_key_logout").unwrap();
    std::fs::write(env.path().join("rayu-apikey-state.json"), "{}").unwrap();
    assert!(has_saved_api_key());
    assert!(has_usable_session());

    logout_api_key().unwrap();

    assert!(!has_saved_api_key());
    assert!(!env.path().join("rayu-apikey-state.json").exists());
    assert!(
        !env_path.exists()
            || !std::fs::read_to_string(&env_path)
                .unwrap()
                .contains("RAYU_API_KEY=")
    );
    // OAuth session stays intact when only clearing the saved API key.
    assert!(has_usable_session());
    assert_eq!(gateway_credential().await.as_deref(), Some("access-fresh"));

    drop(env);
}

#[test]
fn turn_readiness_error_checks_client_product_session_not_cli_session() {
    use crate::provider::{MultiProvider, Provider};
    use rayucode_core::product::Product;

    struct DummyRayuProvider;

    #[async_trait::async_trait]
    impl Provider for DummyRayuProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            anyhow::bail!("unused in readiness test")
        }

        fn name(&self) -> &str {
            RAYU_PROVIDER_DISPLAY_NAME
        }

        fn model(&self) -> String {
            "rayu:test-model".to_string()
        }

        fn set_model(&self, _model: &str) -> anyhow::Result<()> {
            Ok(())
        }

        fn available_models(&self) -> Vec<&'static str> {
            vec!["rayu:test-model"]
        }

        fn fork(&self) -> std::sync::Arc<dyn Provider> {
            std::sync::Arc::new(DummyRayuProvider)
        }
    }

    let env = RayuTestEnv::new();
    let _rayu_only = scoped_other_providers_enabled_for_tests(false);
    let prev_require_auth = std::env::var_os("RAYU_REQUIRE_AUTH");
    crate::env::set_var("RAYU_REQUIRE_AUTH", "1");

    // Only VS Code is logged in (~/.rayu/auth/vscode.json); CLI has no rayu-auth.json.
    let vscode_session = RayuSession {
        access_token: "vscode-jwt".into(),
        refresh_token: "vscode-rt".into(),
        expires_at: future_ms(),
        user: RayuSessionUser {
            id: 7,
            email: Some("vscode@rayu.test".into()),
            display_name: Some("VS Code User".into()),
            avatar_url: None,
            role: "user".into(),
        },
    };
    write_session_for(Product::Vscode, &vscode_session).unwrap();
    assert!(!session_path_for(Product::Cli).exists());
    assert!(has_credentials_for(Product::Vscode));
    assert!(!has_credentials_for(Product::Cli));

    let vscode_multi =
        MultiProvider::from_auth_status(crate::auth::AuthStatus::check_for(Product::Vscode));
    vscode_multi.install_rayu_provider_for_tests(std::sync::Arc::new(DummyRayuProvider));
    assert_eq!(
        vscode_multi.turn_readiness_error(),
        None,
        "VS Code turn readiness must check auth/vscode.json, not CLI rayu-auth.json"
    );

    let cli_multi =
        MultiProvider::from_auth_status(crate::auth::AuthStatus::check_for(Product::Cli));
    cli_multi.install_rayu_provider_for_tests(std::sync::Arc::new(DummyRayuProvider));
    let cli_err = cli_multi
        .turn_readiness_error()
        .expect("CLI without rayu-auth.json must still fail readiness");
    assert!(cli_err.contains("Rayu authentication required"));

    match prev_require_auth {
        Some(v) => crate::env::set_var("RAYU_REQUIRE_AUTH", v),
        None => crate::env::remove_var("RAYU_REQUIRE_AUTH"),
    }
    drop(env);
}

#[test]
fn rayu_session_deserializes_string_user_id_and_missing_or_null_role() {
    use rayucode_core::product::Product;

    let env = RayuTestEnv::new();
    let path = session_path_for(Product::Vscode);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    // String numeric user.id and missing role (as some web/TS auth writers emit)
    std::fs::write(
        &path,
        r#"{"accessToken":"tok-1","refreshToken":"ref-1","expiresAt":9999999999999,"user":{"id":"42","email":"u@rayu.test"}}"#,
    )
    .unwrap();
    let parsed = read_session_for(Product::Vscode).expect("string id + omitted role must parse");
    assert_eq!(parsed.user.id, 42);
    assert_eq!(parsed.user.role, "user");

    // Non-numeric UUID id and explicit null role
    std::fs::write(
        &path,
        r#"{"accessToken":"tok-2","refreshToken":"ref-2","expiresAt":9999999999999,"user":{"id":"usr_abc","role":null}}"#,
    )
    .unwrap();
    let parsed_uuid = read_session_for(Product::Vscode).expect("uuid id + null role must parse");
    assert_eq!(parsed_uuid.user.id, 0);
    assert_eq!(parsed_uuid.user.role, "user");

    drop(env);
}

#[test]
fn sync_after_api_key_file_update_for_only_clears_calling_product_session() {
    use rayucode_core::product::Product;

    let env = RayuTestEnv::new();
    let make_session = |tok: &str| RayuSession {
        access_token: tok.into(),
        refresh_token: "rt".into(),
        expires_at: future_ms(),
        user: RayuSessionUser {
            id: 9,
            email: Some("user@rayu.test".into()),
            display_name: None,
            avatar_url: None,
            role: "user".into(),
        },
    };
    write_session_for(Product::Cli, &make_session("cli-tok")).unwrap();
    write_session_for(Product::Vscode, &make_session("vscode-tok")).unwrap();

    sync_after_api_key_file_update_for(Product::Vscode, true);

    assert!(
        !session_path_for(Product::Vscode).exists(),
        "target product session must be cleared when switching to API key"
    );
    assert!(
        session_path_for(Product::Cli).exists(),
        "CLI session must not be wiped by VS Code API key update"
    );

    drop(env);
}

#[tokio::test]
async fn proactive_refresh_transient_failure_reuses_still_valid_access_token() {
    let env = RayuTestEnv::new();
    // Expires in 30s: inside the 60s proactive refresh skew, but still valid!
    let expires_in_30s = chrono::Utc::now().timestamp_millis() + 30_000;
    write_stored_session(&env, expires_in_30s);
    let (base, _requests) = mock_server(vec![(
        429,
        r#"{"error":"too many requests"}"#.into(),
        Duration::ZERO,
    )]);
    crate::env::set_var("RAYU_API_URL", &base);

    assert_eq!(
        access_token().await.as_deref(),
        Some("access-fresh"),
        "proactive refresh 429 must reuse the still-unexpired access token"
    );
    assert!(read_session().is_some(), "session must be preserved on 429");
}

#[tokio::test]
async fn expired_session_transient_503_retries_and_succeeds() {
    let env = RayuTestEnv::new();
    write_stored_session(&env, past_ms());
    let renewed = serde_json::json!({
        "accessToken": "access-after-retry",
        "refreshToken": "refresh-after-retry",
        "expiresAt": future_ms(),
    });
    let (base, requests) = mock_server(vec![
        (
            503,
            r#"{"error":"temporarily unavailable"}"#.into(),
            Duration::ZERO,
        ),
        (200, renewed.to_string(), Duration::ZERO),
    ]);
    crate::env::set_var("RAYU_API_URL", &base);

    assert_eq!(
        access_token().await.as_deref(),
        Some("access-after-retry"),
        "transient 503 during refresh must retry and succeed"
    );
    assert_eq!(requests.iter().count(), 2);
}

#[tokio::test]
async fn expired_session_429_and_401_return_distinct_typed_credential_errors() {
    use rayucode_core::product::Product;

    // 429 with Retry-After > 5s returns TransientRefreshFailed immediately with retry_after_secs.
    let env = RayuTestEnv::new();
    write_stored_session(&env, past_ms());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = r#"{"error":"rate limited"}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 9\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    crate::env::set_var("RAYU_API_URL", &base);

    let err = gateway_credential_result_for(Product::Cli)
        .await
        .expect_err("429 must return typed transient error");
    assert_eq!(
        err,
        GatewayCredentialError::TransientRefreshFailed {
            status: Some(429),
            retry_after_secs: Some(9),
            detail: "HTTP 429".into(),
        }
    );
    assert!(
        !err.to_string()
            .to_ascii_lowercase()
            .contains("no rayu credentials")
    );
    assert!(read_session().is_some(), "429 must preserve stored session");
    server.join().unwrap();
    drop(env);

    // 401 returns SessionExpired and clears the session.
    let env = RayuTestEnv::new();
    write_stored_session(&env, past_ms());
    let (base, _requests) =
        mock_server(vec![(401, r#"{"error":"revoked"}"#.into(), Duration::ZERO)]);
    crate::env::set_var("RAYU_API_URL", &base);

    let err = gateway_credential_result_for(Product::Cli)
        .await
        .expect_err("401 must return SessionExpired");
    assert!(
        matches!(err, GatewayCredentialError::SessionExpired { .. }),
        "expected SessionExpired, got {err:?}"
    );
    assert!(read_session().is_none(), "401 must clear stored session");
    drop(env);

    // No session and no API key returns NotConfigured.
    let env = RayuTestEnv::new();
    let err = gateway_credential_result_for(Product::Cli)
        .await
        .expect_err("missing auth must return NotConfigured");
    assert_eq!(err, GatewayCredentialError::NotConfigured);
    drop(env);
}

#[tokio::test]
async fn cross_process_refresh_lock_waits_and_adopts_renewed_session_without_network() {
    use rayucode_core::product::Product;

    let env = RayuTestEnv::new();
    write_stored_session(&env, past_ms());
    // Dead port: any accidental network call would fail.
    let dead_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    crate::env::set_var("RAYU_API_URL", format!("http://127.0.0.1:{dead_port}"));

    // Simulate another process holding the refresh lock while renewing rayu-auth.json.
    let lock_path = super::refresh::refresh_lock_path_for(Product::Cli);
    let session_path = session_path_for(Product::Cli);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock_file.lock().unwrap();

    let renewed_json = serde_json::json!({
        "accessToken": "access-from-other-process",
        "refreshToken": "refresh-from-other-process",
        "expiresAt": future_ms(),
        "user": {"id": 7, "email": "seven@example.invalid", "displayName": "Seven", "avatarUrl": null, "role": "user"}
    })
    .to_string();

    let peer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        std::fs::write(&session_path, renewed_json).unwrap();
        let _ = lock_file.unlock();
    });

    let token = access_token_result_for(Product::Cli)
        .await
        .expect("should adopt token renewed by peer process");
    assert_eq!(token, "access-from-other-process");
    peer.join().unwrap();
    drop(env);
}
