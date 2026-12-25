use super::*;

#[tokio::test]
async fn shared_daemon_forks_isolate_product_tokens_headers_and_catalogs() {
    let test = test_env();
    let write_user = |product: rayucode_core::product::Product, id: i64, token: &str| {
        rayucode_base::rayu::write_session_for(
            product,
            &rayucode_base::rayu::RayuSession {
                access_token: token.into(),
                refresh_token: format!("refresh-{id}"),
                expires_at: now_ms() + 3_600_000,
                user: rayucode_base::rayu::RayuSessionUser {
                    id,
                    email: Some(format!("user{id}@example.invalid")),
                    display_name: None,
                    avatar_url: None,
                    role: "user".into(),
                },
            },
        )
        .unwrap();
    };
    write_user(
        rayucode_core::product::Product::Desktop,
        101,
        "jwt-desktop-101",
    );
    write_user(
        rayucode_core::product::Product::Vscode,
        202,
        "jwt-vscode-202",
    );

    // Mock 2 entitlements fetches + 2 gateway completions (Desktop then VS Code).
    let (addr, server) = spawn_mock_with_headers(vec![
        (
            "200 OK",
            "",
            r#"{"allowedModels":[{"code":"desktop-pro-model","label":"Desktop Pro"}]}"#.to_string(),
        ),
        (
            "200 OK",
            "",
            r#"{"allowedModels":[{"code":"vscode-lite-model","label":"VS Code Lite"}]}"#
                .to_string(),
        ),
        ("200 OK", "", complete_sse("desktop ok")),
        ("200 OK", "", complete_sse("vscode ok")),
    ]);
    test.env.set("RAYU_API_URL", format!("http://{addr}"));
    test.env.set("RAYU_GATEWAY_URL", format!("http://{addr}"));

    let root = RayuProvider::new();
    let desktop = root.fork();
    let vscode = root.fork();
    let cli = root.fork();
    desktop.set_client_product(rayucode_core::product::Product::Desktop);
    vscode.set_client_product(rayucode_core::product::Product::Vscode);
    cli.set_client_product(rayucode_core::product::Product::Cli);

    assert_ne!(
        desktop.catalog_sharing_identity(),
        vscode.catalog_sharing_identity()
    );
    assert_ne!(
        desktop.catalog_sharing_identity(),
        cli.catalog_sharing_identity()
    );

    desktop.prefetch_models().await.unwrap();
    vscode.prefetch_models().await.unwrap();
    assert_eq!(
        desktop.available_models_display(),
        vec!["desktop-pro-model"]
    );
    assert_eq!(vscode.available_models_display(), vec!["vscode-lite-model"]);
    assert!(cli.available_models_display().is_empty());

    // Stream completions from both forked handles sharing the same Arc<CatalogCache>.
    let d_stream = desktop
        .complete(&user_message("hi desktop"), &[], "", None)
        .await
        .unwrap();
    let d_events: Vec<StreamEvent> = d_stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(text_after_rollback(&d_events), "desktop ok");

    let v_stream = vscode
        .complete(&user_message("hi vscode"), &[], "", None)
        .await
        .unwrap();
    let v_events: Vec<StreamEvent> = v_stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(text_after_rollback(&v_events), "vscode ok");

    // Signed-out CLI must fail without inheriting Desktop or VS Code tokens.
    let cli_err = cli
        .complete(&user_message("hi cli"), &[], "", None)
        .await
        .err()
        .expect("signed-out CLI must fail");
    assert!(
        cli_err.to_string().contains("No Rayu") || cli_err.to_string().contains("No Rayu models"),
        "{cli_err}"
    );

    let captured = server.join().unwrap();
    assert_eq!(captured.len(), 4);
    assert_eq!(
        captured[0].header("authorization"),
        Some("Bearer jwt-desktop-101")
    );
    assert_eq!(
        captured[1].header("authorization"),
        Some("Bearer jwt-vscode-202")
    );
    assert_eq!(
        captured[2].header("authorization"),
        Some("Bearer jwt-desktop-101")
    );
    assert_eq!(captured[2].header("x-rayu-client"), Some("studio"));
    assert_eq!(
        captured[3].header("authorization"),
        Some("Bearer jwt-vscode-202")
    );
    assert_eq!(captured[3].header("x-rayu-client"), Some("rayucode"));

    // Invalidating Desktop's catalog on logout must leave VS Code's memory catalog intact.
    desktop.on_auth_changed();
    assert_eq!(vscode.available_models_display(), vec!["vscode-lite-model"]);
}

#[tokio::test]
async fn default_subagent_model_api_key_lifecycle_refresh_clear_and_failure_preservation() {
    use rayucode_provider_core::HostedDefaultSubagentModel;

    let test = test_env();
    let provider_no_creds = RayuProvider::new();
    assert_eq!(
        provider_no_creds.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::NotApplicable
    );

    test.env
        .set("RAYU_API_KEY", "rayu_sk_live_subagent_default_lifecycle");
    let first = r#"{
        "object": "list",
        "data": [
            {"id": "rayu-main-future-7", "object": "model", "owned_by": "rayu", "supportsTools": true},
            {"id": "rayu-worker-future-9", "object": "model", "owned_by": "rayu", "supportsTools": true}
        ],
        "defaultSubagentModel": "rayu-worker-future-9",
        "subagentTiers": {"fast": "rayu-main-future-7", "balanced": "rayu-main-future-7", "capable": "rayu-main-future-7"}
    }"#
    .to_string();
    let reassigned = r#"{
        "object": "list",
        "data": [
            {"id": "rayu-main-future-7", "object": "model", "owned_by": "rayu", "supportsTools": true},
            {"id": "rayu-worker-future-10", "object": "model", "owned_by": "rayu", "supportsTools": true}
        ],
        "defaultSubagentModel": "rayu-worker-future-10"
    }"#
    .to_string();
    let cleared = r#"{
        "object": "list",
        "data": [
            {"id": "rayu-main-future-7", "object": "model", "owned_by": "rayu", "supportsTools": true},
            {"id": "rayu-worker-future-10", "object": "model", "owned_by": "rayu", "supportsTools": true}
        ]
    }"#
    .to_string();
    let (address, server) = spawn_mock(vec![
        ("200 OK", first),
        ("200 OK", reassigned),
        ("503 Service Unavailable", r#"{"error":"down"}"#.to_string()),
        ("200 OK", "not-valid-json".to_string()),
        (
            "200 OK",
            r#"{"object":"list","data":[],"defaultSubagentModel":42}"#.to_string(),
        ),
        ("200 OK", cleared),
    ]);
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{address}"));

    let provider = RayuProvider::new();
    // Cold cache before first fetch.
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::CatalogCold
    );

    // Normal prefetch loads arbitrary future model ID from defaultSubagentModel (ignoring subagentTiers).
    provider.prefetch_models().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-future-9".into())
    );
    assert_eq!(
        default_subagent_model_for(Product::Cli),
        HostedDefaultSubagentModel::Configured("rayu-worker-future-9".into())
    );

    // Forced refresh bypasses fresh memory + disk cache and picks up reassignment.
    provider.refresh_model_catalog().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-future-10".into())
    );

    // 503, malformed JSON, and non-string defaultSubagentModel all preserve last-good default.
    assert!(provider.refresh_model_catalog().await.is_err());
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-future-10".into())
    );
    assert!(provider.refresh_model_catalog().await.is_err());
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-future-10".into())
    );
    assert!(provider.refresh_model_catalog().await.is_err());
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-future-10".into())
    );

    // Successful refresh omitting defaultSubagentModel clears the previous default (memory + disk).
    provider.refresh_model_catalog().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Unset
    );
    // Fresh RayuProvider reading from disk also sees Unset (not the old default).
    let fresh_provider = RayuProvider::new();
    assert_eq!(
        fresh_provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Unset
    );

    assert_eq!(server.join().unwrap().len(), 6);
}

#[tokio::test]
async fn default_subagent_model_jwt_older_endpoint_and_ineligible_values() {
    use rayucode_provider_core::HostedDefaultSubagentModel;

    let test = test_env();
    write_test_session();

    // Older endpoint: only legacy subagentTiers, no defaultSubagentModel -> Unset.
    let legacy = r#"{
        "allowedModels": [{"code": "rayu-main-a", "supportsTools": true}],
        "hostedModels": [
            {"code": "rayu-main-a", "supportsTools": true},
            {"code": "rayu-locked-b", "supportsTools": true}
        ],
        "subagentTiers": {"fast": "rayu-main-a", "balanced": "rayu-main-a", "capable": "rayu-main-a"}
    }"#
    .to_string();
    // Ineligible defaultSubagentModel (locked / not in allowedModels) -> Unset.
    let ineligible_locked = r#"{
        "allowedModels": [{"code": "rayu-main-a", "supportsTools": true}],
        "hostedModels": [
            {"code": "rayu-main-a", "supportsTools": true},
            {"code": "rayu-locked-b", "supportsTools": true}
        ],
        "defaultSubagentModel": "rayu-locked-b"
    }"#
    .to_string();
    // Eligible arbitrary future model ID -> Configured.
    let eligible = r#"{
        "allowedModels": [
            {"code": "rayu-main-a", "supportsTools": true},
            {"code": "rayu-future-worker-2030", "supportsTools": true}
        ],
        "defaultSubagentModel": "rayu-future-worker-2030"
    }"#
    .to_string();
    // Explicit null clears it -> Unset.
    let cleared_null = r#"{
        "allowedModels": [
            {"code": "rayu-main-a", "supportsTools": true},
            {"code": "rayu-future-worker-2030", "supportsTools": true}
        ],
        "defaultSubagentModel": null
    }"#
    .to_string();

    let (address, server) = spawn_mock(vec![
        ("200 OK", legacy),
        ("200 OK", ineligible_locked),
        ("200 OK", eligible),
        ("200 OK", cleared_null),
    ]);
    test.env.set("RAYU_API_URL", format!("http://{address}"));

    let provider = RayuProvider::new();
    provider.prefetch_models().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Unset
    );

    provider.refresh_model_catalog().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Unset
    );

    provider.refresh_model_catalog().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-future-worker-2030".into())
    );

    provider.refresh_model_catalog().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Unset
    );

    assert_eq!(server.join().unwrap().len(), 4);
}

#[tokio::test]
async fn default_subagent_model_is_isolated_across_endpoints_auth_changes_and_revocations() {
    use rayucode_provider_core::HostedDefaultSubagentModel;

    let test = test_env();
    let (addr_a, server_a) = spawn_mock(vec![(
        "200 OK",
        r#"{"object":"list","data":[{"id":"rayu-ep-a-worker","supportsTools":true}],"defaultSubagentModel":"rayu-ep-a-worker"}"#
            .to_string(),
    )]);
    let (addr_b, server_b) = spawn_mock(vec![(
        "200 OK",
        r#"{"object":"list","data":[{"id":"rayu-ep-b-worker","supportsTools":true}]}"#.to_string(),
    )]);

    // Endpoint A sets a default.
    test.env.set("RAYU_API_KEY", "rayu_sk_live_iso_key_1");
    test.env.set("RAYU_GATEWAY_URL", format!("http://{addr_a}"));
    let provider_a = RayuProvider::new();
    provider_a.prefetch_models().await.unwrap();
    assert_eq!(
        provider_a.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-ep-a-worker".into())
    );

    // Endpoint B has no default and must not inherit Endpoint A's default.
    test.env.set("RAYU_GATEWAY_URL", format!("http://{addr_b}"));
    let provider_b = RayuProvider::new();
    assert_eq!(
        provider_b.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::CatalogCold
    );
    provider_b.prefetch_models().await.unwrap();
    assert_eq!(
        provider_b.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Unset
    );

    // Back to Endpoint A, switch API key: must not reuse key 1's cached default.
    test.env.set("RAYU_GATEWAY_URL", format!("http://{addr_a}"));
    test.env.set("RAYU_API_KEY", "rayu_sk_live_iso_key_2");
    assert_eq!(
        provider_a.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::CatalogCold
    );

    // Back to key 1, then revoke/invalidate credentials -> memory AND disk cleared.
    test.env.set("RAYU_API_KEY", "rayu_sk_live_iso_key_1");
    assert_eq!(
        provider_a.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-ep-a-worker".into())
    );
    provider_a.invalidate_credentials().await;
    assert_eq!(
        provider_a.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::CatalogCold
    );

    // Sign-out (no credentials) -> NotApplicable.
    test.env.remove("RAYU_API_KEY");
    provider_a.on_auth_changed();
    assert_eq!(
        provider_a.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::NotApplicable
    );

    assert_eq!(server_a.join().unwrap().len(), 1);
    assert_eq!(server_b.join().unwrap().len(), 1);
}

#[tokio::test]
async fn cross_process_disk_refresh_updates_warm_memory_default_subagent_model() {
    use rayucode_provider_core::HostedDefaultSubagentModel;

    let test = test_env();
    let (address, server) = spawn_mock(vec![(
        "200 OK",
        r#"{"object":"list","data":[{"id":"rayu-worker-b","supportsTools":true},{"id":"rayu-worker-e","supportsTools":true}],"defaultSubagentModel":"rayu-worker-b"}"#
            .to_string(),
    )]);
    test.env.set("RAYU_API_KEY", "rayu_sk_live_cross_proc_key");
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{address}"));

    let provider = RayuProvider::new();
    provider.prefetch_models().await.unwrap();
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-b".into())
    );

    // Simulate another process (the shared daemon) refreshing the disk cache
    // after an admin changes the default from B -> E, with a newer timestamp.
    let (route, endpoint, scope) =
        crate::catalog::current_route_for(rayucode_core::product::Product::current())
            .expect("route");
    let updated_models = crate::catalog::parse_gateway_models(
        r#"{"object":"list","data":[{"id":"rayu-worker-b","supportsTools":true},{"id":"rayu-worker-e","supportsTools":true}],"defaultSubagentModel":"rayu-worker-e"}"#,
    )
    .unwrap()
    .models;
    // Sleep briefly so the filesystem mtime advances even within the same second.
    std::thread::sleep(std::time::Duration::from_millis(20));
    crate::catalog::save_disk(
        &endpoint,
        route,
        &scope,
        &updated_models,
        Some("rayu-worker-e"),
        &std::collections::HashMap::new(),
    );

    // A long-lived TUI client reading `hosted_default_subagent_model()` must
    // immediately see the refreshed disk snapshot without restarting.
    assert_eq!(
        provider.hosted_default_subagent_model(),
        HostedDefaultSubagentModel::Configured("rayu-worker-e".into())
    );

    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn proactive_refresh_429_reuses_still_valid_jwt_and_completes_turn() {
    let test = test_env();
    // Expires in 30s (within the 60s proactive refresh skew, still valid).
    let session = rayucode_base::rayu::RayuSession {
        access_token: "jwt-still-valid-30s".to_string(),
        refresh_token: "refresh-token-1".to_string(),
        expires_at: now_ms() + 30_000,
        user: rayucode_base::rayu::RayuSessionUser {
            id: 42,
            email: Some("dev@example.com".to_string()),
            display_name: None,
            avatar_url: None,
            role: "user".to_string(),
        },
    };
    rayucode_base::rayu::write_session(&session).unwrap();

    let (api_addr, api_server) = spawn_mock_with_headers(vec![(
        "429 Too Many Requests",
        "Retry-After: 10\r\n",
        r#"{"error":"rate limited"}"#.to_string(),
    )]);
    let (gw_addr, gw_server) = spawn_mock(vec![("200 OK", complete_sse("proactive fallback ok"))]);
    test.env.set("RAYU_API_URL", format!("http://{api_addr}"));
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{gw_addr}"));

    let provider = RayuProvider::new();
    provider.set_model("deepseek-test").unwrap();
    let stream = provider
        .complete(&user_message("hi"), &[], "", None)
        .await
        .expect("proactive refresh 429 must reuse still-valid JWT and complete");
    let items: Vec<_> = stream.collect().await;
    let events: Vec<StreamEvent> = items.into_iter().map(|i| i.unwrap()).collect();
    assert_eq!(text_after_rollback(&events), "proactive fallback ok");

    let gw_reqs = gw_server.join().unwrap();
    assert_eq!(gw_reqs.len(), 1);
    assert_eq!(
        gw_reqs[0].header("authorization"),
        Some("Bearer jwt-still-valid-30s")
    );
    assert_eq!(api_server.join().unwrap().len(), 1);
    assert!(
        rayucode_base::rayu::read_session().is_some(),
        "session file must stay intact"
    );
}

#[tokio::test]
async fn expired_jwt_transient_refresh_failure_retries_and_never_claims_missing_credentials() {
    let test = test_env();
    let expired = rayucode_base::rayu::RayuSession {
        access_token: "jwt-expired".to_string(),
        refresh_token: "refresh-token-1".to_string(),
        expires_at: now_ms() - 10_000,
        user: rayucode_base::rayu::RayuSessionUser {
            id: 42,
            email: Some("dev@example.com".to_string()),
            display_name: None,
            avatar_url: None,
            role: "user".to_string(),
        },
    };
    rayucode_base::rayu::write_session(&expired).unwrap();

    // All refresh attempts fail transiently (2 attempts per open_attempt * MAX_ATTEMPTS).
    let replies = vec![
        (
            "503 Service Unavailable",
            "",
            r#"{"error":"down"}"#.to_string()
        );
        (retry::MAX_ATTEMPTS as usize) * 2
    ];
    let (api_addr, api_server) = spawn_mock_with_headers(replies);
    let (gw_addr, _gw_server) = spawn_mock(vec![]);
    test.env.set("RAYU_API_URL", format!("http://{api_addr}"));
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{gw_addr}"));

    let provider = RayuProvider::new();
    provider.set_model("deepseek-test").unwrap();
    let err = match provider.complete(&user_message("hi"), &[], "", None).await {
        Err(err) => err,
        Ok(_) => panic!("exhausted transient refresh must return error"),
    };
    let text = format!("{err:#}");
    assert!(
        text.contains("Could not renew your Rayu session temporarily"),
        "expected transient refresh error, got: {text}"
    );
    assert!(
        !text.to_ascii_lowercase().contains("no rayu credentials"),
        "transient refresh error must never claim missing credentials: {text}"
    );
    assert!(
        !text.to_ascii_lowercase().contains("/login"),
        "transient refresh error must not ask user to /login: {text}"
    );
    assert!(
        rayucode_base::rayu::read_session().is_some(),
        "transient refresh exhaustion must preserve the stored session"
    );
    assert_eq!(
        api_server.join().unwrap().len(),
        (retry::MAX_ATTEMPTS as usize) * 2
    );
}

#[test]
fn cloudflare_1015_and_explicit_transient_reasons_allow_up_to_60s_retry_after() {
    use retry::is_transient_capacity as t;
    assert!(
        t(429, "error code: 1015", Some(Duration::from_secs(35))),
        "Cloudflare 1015 with Retry-After: 35s must be treated as transient capacity"
    );
    assert!(
        t(
            429,
            r#"{"reason":"ingress_rate_limit"}"#,
            Some(Duration::from_secs(45))
        ),
        "explicit transient reason with Retry-After: 45s must be treated as transient capacity"
    );
    assert!(
        !t(429, "error code: 1015", Some(Duration::from_secs(90))),
        "Retry-After above 60s must still not block the turn"
    );
}

#[tokio::test]
async fn open_with_retry_tracks_capacity_budget_independently_of_transport_time() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let open: retry::OpenFn = Arc::new(move |_mode| {
        let idx = calls_ref.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            match idx {
                0 => {
                    // Transport attempt duration exceeds `capacity_budget`,
                    // proving transport time does not consume capacity budget.
                    tokio::time::sleep(Duration::from_millis(1_200)).await;
                    Err(anyhow::anyhow!(
                        "Failed to send Rayu gateway request: error decoding response body"
                    ))
                }
                1 => {
                    let gw_err = rayucode_base::rayu::RayuGatewayError::from_http_response(
                        429,
                        r#"{"reason":"gateway_capacity","transient":true}"#,
                        Some("gateway_capacity"),
                        Some(1),
                        rayucode_base::rayu::RayuErrorContext::default(),
                    );
                    let mut headers = reqwest::header::HeaderMap::new();
                    headers.insert(reqwest::header::RETRY_AFTER, "1".parse().unwrap());
                    let retry_after = rayucode_provider_core::retry_after::retry_after(&headers);
                    Err(retry::CapacityError::from_gateway(gw_err, retry_after).into())
                }
                _ => Ok(stream_of(vec![Ok(StreamEvent::TextDelta(
                    "capacity-independent-ok".into(),
                ))])),
            }
        })
    });

    let (stream, _attempt) = retry::open_with_retry_config(
        &open,
        None,
        retry::RetryPolicyConfig {
            capacity_budget: Duration::from_millis(1_100),
            connectivity_window: Duration::from_secs(5),
        },
    )
    .await
    .expect("transport retry duration must not consume capacity wait budget");
    let events: Vec<_> = stream.collect().await;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(matches!(
        &events[0],
        Ok(StreamEvent::TextDelta(text)) if text == "capacity-independent-ok"
    ));
}

#[tokio::test]
async fn http2_error_triggers_fresh_http1_transport_mode_on_retry() {
    let modes = Arc::new(Mutex::new(Vec::<retry::RetryTransportMode>::new()));
    let modes_ref = Arc::clone(&modes);
    let open: retry::OpenFn = Arc::new(move |mode| {
        let modes_ref = Arc::clone(&modes_ref);
        Box::pin(async move {
            let mut guard = modes_ref.lock().unwrap();
            let idx = guard.len();
            guard.push(mode);
            drop(guard);
            match idx {
                0 => Err(anyhow::anyhow!(
                    "Failed to send Rayu gateway request: http2 error: stream error received: unspecific protocol error detected"
                )),
                _ => Ok(stream_of(vec![Ok(StreamEvent::TextDelta(
                    "h1-recovered".into(),
                ))])),
            }
        })
    });

    let (stream, attempt) = retry::open_with_retry_config(
        &open,
        None,
        retry::RetryPolicyConfig {
            capacity_budget: Duration::from_secs(10),
            connectivity_window: Duration::from_secs(5),
        },
    )
    .await
    .expect("HTTP/2 protocol error must recover on fresh HTTP/1.1 connection");
    let _events: Vec<_> = stream.collect().await;
    assert_eq!(attempt, 2);
    assert_eq!(
        *modes.lock().unwrap(),
        vec![
            retry::RetryTransportMode::Pooled,
            retry::RetryTransportMode::FreshHttp1
        ]
    );
}

#[tokio::test]
async fn connectivity_interruption_retries_across_recovery_window_and_bounds_on_timeout() {
    // 1) Recovers even after 4 consecutive connect timeouts (beyond MAX_ATTEMPTS=3).
    let modes = Arc::new(Mutex::new(Vec::<retry::RetryTransportMode>::new()));
    let modes_ref = Arc::clone(&modes);
    let open: retry::OpenFn = Arc::new(move |mode| {
        let modes_ref = Arc::clone(&modes_ref);
        Box::pin(async move {
            let mut guard = modes_ref.lock().unwrap();
            let idx = guard.len();
            guard.push(mode);
            drop(guard);
            if idx < 4 {
                Err(anyhow::anyhow!(
                    "Failed to send Rayu gateway request: client error (Connect): operation timed out"
                ))
            } else {
                Ok(stream_of(vec![Ok(StreamEvent::TextDelta(
                    "reconnected".into(),
                ))]))
            }
        })
    });

    let (stream, _attempt) = retry::open_with_retry_config(
        &open,
        None,
        retry::RetryPolicyConfig {
            capacity_budget: Duration::from_secs(10),
            connectivity_window: Duration::from_millis(1_500),
        },
    )
    .await
    .expect("connectivity recovery window must survive more than 3 connect failures");
    let events: Vec<_> = stream.collect().await;
    assert!(matches!(
        &events[0],
        Ok(StreamEvent::TextDelta(text)) if text == "reconnected"
    ));
    let recorded = modes.lock().unwrap().clone();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[0], retry::RetryTransportMode::Pooled);
    assert!(
        recorded[1..]
            .iter()
            .all(|m| *m == retry::RetryTransportMode::Fresh),
        "connectivity retries must use fresh connections: {recorded:?}"
    );

    // 2) Stops cleanly once connectivity recovery window elapses.
    let failing: retry::OpenFn = Arc::new(|_| {
        Box::pin(async {
            Err(anyhow::anyhow!(
                "Failed to send Rayu gateway request: client error (Connect): operation timed out"
            ))
        })
    });
    let started = std::time::Instant::now();
    let err = retry::open_with_retry_config(
        &failing,
        None,
        retry::RetryPolicyConfig {
            capacity_budget: Duration::from_secs(10),
            connectivity_window: Duration::from_millis(350),
        },
    )
    .await
    .err()
    .expect("exhausted connectivity window must return error");
    assert!(err.to_string().contains("operation timed out"));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "connectivity recovery must remain bounded by window"
    );
}

#[tokio::test]
async fn on_auth_changed_while_signed_in_preserves_last_good_catalog_on_429() {
    let test = test_env();
    let (address, server) = spawn_mock_with_headers(vec![
        (
            "200 OK",
            "",
            r#"{"object":"list","data":[{"id":"rayu-last-good-model","supportsTools":true}]}"#
                .to_string(),
        ),
        (
            "429 Too Many Requests",
            "Retry-After: 10\r\n",
            r#"{"error":{"message":"rate limited"}}"#.to_string(),
        ),
    ]);
    test.env.set("RAYU_API_KEY", "rayu_sk_live_last_good_key");
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{address}"));

    let provider = RayuProvider::new();
    provider.prefetch_models().await.unwrap();
    assert_eq!(
        provider.available_models_display(),
        vec!["rayu-last-good-model"]
    );

    // Auth change notification while still signed in must mark cache stale
    // WITHOUT wiping last-good models/disk cache so a subsequent 429 still
    // serves the last known catalog instead of 0 models.
    provider.on_auth_changed();
    assert_eq!(
        provider.available_models_display(),
        vec!["rayu-last-good-model"],
        "on_auth_changed while signed in must preserve last-good catalog"
    );
    let refresh_err = provider.prefetch_models().await;
    assert!(
        refresh_err.is_err(),
        "stale cache must trigger live fetch which gets 429"
    );
    assert_eq!(
        provider.available_models_display(),
        vec!["rayu-last-good-model"],
        "429 after on_auth_changed must still preserve last-good catalog"
    );
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn concurrent_force_refresh_coalesces_into_single_live_fetch() {
    let test = test_env();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let request_count = Arc::new(AtomicUsize::new(0));
    let count_ref = Arc::clone(&request_count);
    let server = std::thread::spawn(move || {
        // Accept up to 5 requests in case coalescing is broken, with a 150ms delay on each.
        listener.set_nonblocking(false).unwrap();
        for _ in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let n = count_ref.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::sleep(Duration::from_millis(120));
            let body =
                r#"{"object":"list","data":[{"id":"rayu-coalesced-model","supportsTools":true}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            if n == 1 {
                // Keep listening briefly so uncoalesced callers would hit us.
                let _ = listener.set_nonblocking(true);
                let deadline = std::time::Instant::now() + Duration::from_millis(250);
                while std::time::Instant::now() < deadline {
                    if let Ok((mut s, _)) = listener.accept() {
                        let mut b = [0u8; 4096];
                        let _ = s.read(&mut b);
                        count_ref.fetch_add(1, Ordering::SeqCst);
                        let _ = write!(
                            s,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    } else {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                break;
            }
        }
    });

    test.env.set("RAYU_API_KEY", "rayu_sk_live_coalesce_key");
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{address}"));

    let provider = RayuProvider::new();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let p = provider.clone();
        handles.push(tokio::spawn(async move { p.refresh_model_catalog().await }));
    }
    for handle in handles {
        handle.await.unwrap().unwrap();
    }
    server.join().unwrap();
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        1,
        "concurrent force_refresh_models callers must coalesce into 1 live fetch"
    );
}

#[test]
fn loopback_connection_refused_does_not_enter_connectivity_recovery_window() {
    let loopback_err = anyhow::anyhow!(
        "Failed to send Rayu gateway request: error sending request for url (http://127.0.0.1:43210/anthropic/v1/messages): client error (Connect): tcp connect error: Connection refused (os error 111)"
    );
    assert!(
        !retry::is_connectivity_send_error(&loopback_err),
        "loopback connection refused must fail fast under MAX_ATTEMPTS"
    );
    let remote_timeout = anyhow::anyhow!(
        "Failed to send Rayu gateway request: error sending request for url (https://gateway.rayucode.com/anthropic/v1/messages): client error (Connect): operation timed out"
    );
    assert!(retry::is_connectivity_send_error(&remote_timeout));
}

#[tokio::test]
async fn stale_prefetch_begun_before_purchase_cannot_satisfy_later_explicit_refresh() {
    let test = test_env();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let request_count = Arc::new(AtomicUsize::new(0));
    let count_ref = Arc::clone(&request_count);
    let (req1_arrived_tx, req1_arrived_rx) = tokio::sync::oneshot::channel();
    let (release_req1_tx, release_req1_rx) = std::sync::mpsc::channel();
    let mut req1_arrived_tx = Some(req1_arrived_tx);

    let locked_body = r#"{
        "plan":{"code":"pro","name":"Pro","priceCents":2000,"availability":"active"},
        "features":{},
        "allowedModels":[{"code":"base-model","label":"Base Model","contextWindow":128000}],
        "hostedModels":[
            {"code":"base-model","label":"Base Model","contextWindow":128000},
            {"code":"addon-model","label":"Addon Model","contextWindow":200000}
        ]
    }"#;
    let unlocked_body = r#"{
        "plan":{"code":"pro","name":"Pro","priceCents":2000,"availability":"active"},
        "features":{},
        "allowedModels":[
            {"code":"base-model","label":"Base Model","contextWindow":128000},
            {"code":"addon-model","label":"Addon Model","contextWindow":200000}
        ],
        "hostedModels":[
            {"code":"base-model","label":"Base Model","contextWindow":128000},
            {"code":"addon-model","label":"Addon Model","contextWindow":200000}
        ]
    }"#;

    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let _ = listener.set_nonblocking(true);
        let mut idx = 0;
        while idx < 2 && std::time::Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            count_ref.fetch_add(1, Ordering::SeqCst);
            let body = if idx == 0 {
                if let Some(tx) = req1_arrived_tx.take() {
                    let _ = tx.send(());
                }
                let _ = release_req1_rx.recv_timeout(Duration::from_secs(5));
                locked_body
            } else {
                unlocked_body
            };
            idx += 1;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.flush();
        }
    });

    test.env.set("RAYU_API_URL", format!("http://{address}"));
    test.env.remove("RAYU_API_KEY");
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 3_600_000;
    let session = rayucode_base::rayu::RayuSession {
        access_token: "jwt-stale-prefetch-test".to_string(),
        refresh_token: "refresh-stale-prefetch-test".to_string(),
        expires_at,
        user: rayucode_base::rayu::RayuSessionUser {
            id: 4242,
            email: Some("buyer@example.com".to_string()),
            display_name: None,
            avatar_url: None,
            role: "user".to_string(),
        },
    };
    rayucode_base::rayu::write_session(&session).unwrap();

    let provider = RayuProvider::new();
    let prefetch_provider = provider.clone();
    let prefetch_task = tokio::spawn(async move { prefetch_provider.prefetch_models().await });

    // Wait until the pre-purchase prefetch HTTP request is in flight on the server.
    tokio::time::timeout(Duration::from_secs(5), req1_arrived_rx)
        .await
        .expect("prefetch request #1 should reach mock server")
        .expect("req1_arrived sender dropped");

    // Simulate user purchasing the add-on and issuing an explicit refresh while
    // the stale prefetch read is still in flight.
    let refresh_provider = provider.clone();
    let refresh_task = tokio::spawn(async move { refresh_provider.refresh_model_catalog().await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Now release the pre-purchase response.
    release_req1_tx.send(()).unwrap();

    prefetch_task.await.unwrap().unwrap();
    refresh_task.await.unwrap().unwrap();

    let _ = server.join();
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        2,
        "stale prefetch begun before purchase must not satisfy later explicit refresh"
    );
    let addon_available = provider
        .model_routes()
        .into_iter()
        .find(|route| route.model == "addon-model")
        .map(|route| route.available);
    assert_eq!(
        addon_available,
        Some(true),
        "explicit refresh after purchase must expose unlocked addon-model"
    );
}

#[tokio::test]
async fn queued_fetch_bails_when_account_changes_before_gate_acquired() {
    let test = test_env();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let request_count = Arc::new(AtomicUsize::new(0));
    let count_ref = Arc::clone(&request_count);
    let (req1_arrived_tx, req1_arrived_rx) = tokio::sync::oneshot::channel();
    let (release_req1_tx, release_req1_rx) = std::sync::mpsc::channel();
    let mut req1_arrived_tx = Some(req1_arrived_tx);

    let user_a_body = r#"{
        "plan":{"code":"pro","name":"Pro","priceCents":2000,"availability":"active"},
        "features":{},
        "allowedModels":[{"code":"user-a-model","label":"User A Model","contextWindow":128000}],
        "hostedModels":[{"code":"user-a-model","label":"User A Model","contextWindow":128000}]
    }"#;
    let user_b_body = r#"{
        "plan":{"code":"pro","name":"Pro","priceCents":2000,"availability":"active"},
        "features":{},
        "allowedModels":[{"code":"user-b-secret-model","label":"User B Model","contextWindow":128000}],
        "hostedModels":[{"code":"user-b-secret-model","label":"User B Model","contextWindow":128000}]
    }"#;

    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let _ = listener.set_nonblocking(true);
        let mut idx = 0;
        while idx < 2 && std::time::Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            count_ref.fetch_add(1, Ordering::SeqCst);
            let body = if idx == 0 {
                if let Some(tx) = req1_arrived_tx.take() {
                    let _ = tx.send(());
                }
                let _ = release_req1_rx.recv_timeout(Duration::from_secs(5));
                user_a_body
            } else {
                user_b_body
            };
            idx += 1;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.flush();
        }
    });

    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 3_600_000;
    let write_user = |id: i64, token: &str| {
        rayucode_base::rayu::write_session(&rayucode_base::rayu::RayuSession {
            access_token: token.to_string(),
            refresh_token: format!("refresh-{token}"),
            expires_at,
            user: rayucode_base::rayu::RayuSessionUser {
                id,
                email: Some(format!("user{id}@example.com")),
                display_name: None,
                avatar_url: None,
                role: "user".to_string(),
            },
        })
        .unwrap();
    };

    test.env.set("RAYU_API_URL", format!("http://{address}"));
    test.env.remove("RAYU_API_KEY");
    write_user(7001, "jwt-user-a");

    let provider = RayuProvider::new();
    let p1 = provider.clone();
    let fetch_a = tokio::spawn(async move { p1.prefetch_models().await });
    tokio::time::timeout(Duration::from_secs(5), req1_arrived_rx)
        .await
        .expect("User A request should reach mock server")
        .expect("req1 sender dropped");

    // Queue a second refresh for User A while fetch_a holds the gate.
    let p2 = provider.clone();
    let queued_a = tokio::spawn(async move { p2.refresh_model_catalog().await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Switch account to User B before User A's first fetch returns.
    write_user(7002, "jwt-user-b");
    release_req1_tx.send(()).unwrap();

    assert!(
        fetch_a.await.unwrap().is_err(),
        "in-flight User A fetch must abort after account switch"
    );
    assert!(
        queued_a.await.unwrap().is_err(),
        "queued User A refresh must abort after account switch"
    );

    // Verify User A's scope does NOT contain User B's model, and User B fetches cleanly.
    provider.refresh_model_catalog().await.unwrap();
    let user_b_models: Vec<String> = provider
        .model_routes()
        .into_iter()
        .map(|r| r.model)
        .collect();
    assert_eq!(user_b_models, vec!["user-b-secret-model".to_string()]);

    write_user(7001, "jwt-user-a");
    let user_a_models: Vec<String> = provider
        .model_routes()
        .into_iter()
        .map(|r| r.model)
        .collect();
    assert!(
        !user_a_models.iter().any(|m| m == "user-b-secret-model"),
        "User B's model must never leak into User A's scope"
    );
    let _ = server.join();
    assert_eq!(request_count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn rayu_provider_honors_config_default_model_and_reloads_on_fork_for_new_session() {
    let test = test_env();
    let (address, server) = spawn_mock(vec![(
        "200 OK",
        r#"{"object":"list","data":[{"id":"deepseek-v4.1-flash-unlimited","supportsTools":true},{"id":"claude-opus-4-7","supportsTools":true},{"id":"gemini-4-neon","supportsTools":true}]}"#
            .to_string(),
    )]);
    test.env.set("RAYU_API_KEY", "rayu_sk_live_cfg_default_key");
    test.env
        .set("RAYU_GATEWAY_URL", format!("http://{address}"));

    // Seed catalog first without a configured default model.
    let template = RayuProvider::new();
    let identity_before = template.catalog_sharing_identity();
    template.prefetch_models().await.unwrap();
    let identity_after = template.catalog_sharing_identity();
    assert_ne!(
        identity_before, identity_after,
        "live catalog refresh must advance catalog_sharing_identity revision"
    );
    assert_eq!(template.model(), "claude-opus-4-7");

    // Persist a default_model in config.toml after daemon startup; a brand-new
    // session via fork_for_new_session() must pick it up without restarting.
    rayucode_base::config::Config::set_default_model(
        Some("rayu:gemini-4-neon"),
        Some("rayu"),
    )
    .unwrap();

    template.set_session_id("parent-session");
    let fresh = template.fork_for_new_session();
    assert_eq!(fresh.model(), "gemini-4-neon");

    // Ordinary fork() preserves the existing session's active model.
    let resumed = template.fork();
    assert_eq!(resumed.model(), "claude-opus-4-7");

    // Non-Rayu provider-prefixed default_model in config.toml must not be
    // adopted by RayuProvider even when default_provider is unset.
    rayucode_base::config::Config::set_default_model(Some("openai:gpt-5.5"), None).unwrap();
    let non_rayu_default = template.fork_for_new_session();
    assert_eq!(non_rayu_default.model(), "claude-opus-4-7");

    // Explicit set_model on the template (e.g. CLI --model override) stays
    // authoritative across fork_for_new_session() and product switches even
    // when config.toml has a different default_model.
    rayucode_base::config::Config::set_default_model(
        Some("rayu:gemini-4-neon"),
        Some("rayu"),
    )
    .unwrap();
    template.set_model("deepseek-v4.1-flash-unlimited").unwrap();
    let pinned = template.fork_for_new_session();
    pinned.set_client_product(rayucode_core::product::Product::Desktop);
    assert_eq!(pinned.model(), "deepseek-v4.1-flash-unlimited");

    assert_eq!(server.join().unwrap().len(), 1);
}
