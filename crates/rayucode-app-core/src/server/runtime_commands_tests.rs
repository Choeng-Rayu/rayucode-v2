use super::*;
use std::sync::Arc;

#[derive(Default)]
struct NoInferenceProvider {
    tier: std::sync::Mutex<Option<String>>,
}
#[async_trait::async_trait]
impl crate::provider::Provider for NoInferenceProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        panic!("Runtime status commands must never invoke a provider");
    }
    fn name(&self) -> &str {
        "test"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self::default())
    }
    fn service_tier(&self) -> Option<String> {
        self.tier.lock().unwrap().clone()
    }
    fn set_service_tier(&self, tier: &str) -> Result<()> {
        *self.tier.lock().unwrap() = if tier == "off" {
            None
        } else {
            Some(tier.into())
        };
        Ok(())
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn runtime_commands_read_actual_state_without_inference() {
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
    let provider: Arc<dyn crate::provider::Provider> = Arc::new(NoInferenceProvider::default());
    let registry = crate::tool::Registry::new(provider.clone()).await;
    let mut agent = Agent::new_with_initial_working_dir(provider, registry, home.path().to_str());
    for command in [
        RuntimeCommand::Skills,
        RuntimeCommand::Context,
        RuntimeCommand::Info,
        RuntimeCommand::Cache,
        RuntimeCommand::Memory,
        RuntimeCommand::Agents,
        RuntimeCommand::SubagentModel,
        RuntimeCommand::Autoreview,
        RuntimeCommand::Autojudge,
        RuntimeCommand::Transport,
        RuntimeCommand::Fast,
        RuntimeCommand::Telemetry,
    ] {
        let (data, message) = execute(&mut agent, command, &["status".into()], true, Value::Null)
            .await
            .unwrap();
        assert!(data.is_object(), "{command:?}");
        assert!(!message.is_empty(), "{command:?}");
        if command == RuntimeCommand::Skills {
            assert!(
                data["endorsed"]
                    .as_array()
                    .is_some_and(|skills| !skills.is_empty())
            );
            assert!(message.contains("Endorsed skills"));
        }
        if command == RuntimeCommand::Context {
            assert!(data.get("messages").is_some());
            assert!(data["system_prompt"]["pending_memory_included"] == false);
            let breakdown = data
                .get("token_breakdown")
                .expect("token_breakdown present");
            assert!(breakdown.get("system").is_some());
            assert!(breakdown.get("tools").is_some());
            assert!(breakdown.get("memory").is_some());
            assert!(breakdown.get("files").is_some());
            assert!(breakdown.get("messages").is_some());
            assert!(breakdown.get("free").is_some());
        }
    }
    // Test v1.14 runtime commands and enriched Swarm/Overnight without inference.
    for (command, cmd_args) in [
        (RuntimeCommand::Background, vec!["list".into()]),
        (RuntimeCommand::Mcp, vec!["list".into()]),
        (RuntimeCommand::Telegram, vec!["status".into()]),
        (RuntimeCommand::Telegram, vec!["approvals".into()]),
        (
            RuntimeCommand::Telegram,
            vec!["uninstall".into(), "status".into()],
        ),
        (RuntimeCommand::Features, vec!["status".into()]),
        (RuntimeCommand::Doctor, vec!["auth".into()]),
        (RuntimeCommand::Doctor, vec!["providers".into()]),
        (RuntimeCommand::SessionSearch, vec!["test-query".into()]),
        (RuntimeCommand::Schedules, vec!["list".into()]),
        (RuntimeCommand::Ambient, vec!["status".into()]),
        (RuntimeCommand::Ambient, vec!["approvals".into()]),
        (RuntimeCommand::Swarm, vec!["list".into()]),
        (RuntimeCommand::Swarm, vec!["board".into()]),
        (RuntimeCommand::Overnight, vec!["list".into()]),
    ] {
        let (data, message) = execute(&mut agent, command, &cmd_args, true, Value::Null)
            .await
            .unwrap_or_else(|e| panic!("command {command:?} {cmd_args:?} failed: {e:#}"));
        assert!(data.is_object(), "{command:?}");
        assert!(!message.is_empty(), "{command:?}");
    }

    // Verify Features::set persists to config.toml under temp RAYU_HOME.
    let (feat_data, _) = execute(
        &mut agent,
        RuntimeCommand::Features,
        &["set".into(), "mermaid".into(), "false".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(feat_data["key"], "mermaid");
    assert_eq!(feat_data["features"]["mermaid"], false);
    let (feat_status, _) = execute(
        &mut agent,
        RuntimeCommand::Features,
        &["status".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(feat_status["features"]["mermaid"], false);

    // Verify Schedules create -> list -> cancel roundtrip.
    let (created, _) = execute(
        &mut agent,
        RuntimeCommand::Schedules,
        &["create".into(), "30".into(), "Check build health".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    let sched_id = created["schedule"]["id"].as_str().unwrap().to_string();
    let (listed, _) = execute(
        &mut agent,
        RuntimeCommand::Schedules,
        &["list".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(listed["count"], 1);
    let (cancelled, _) = execute(
        &mut agent,
        RuntimeCommand::Schedules,
        &["cancel".into(), sched_id],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(cancelled["cancelled"], true);
    execute(
        &mut agent,
        RuntimeCommand::Autoreview,
        &["on".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(agent.autoreview_enabled(), Some(true));
    execute(
        &mut agent,
        RuntimeCommand::Autojudge,
        &["off".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(agent.autojudge_enabled(), Some(false));
    execute(
        &mut agent,
        RuntimeCommand::Agents,
        &["review".into(), "inherit".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(agent.runtime_agent_model_overrides()["review"], "inherit");
    for alias in ["ultra", "ultrafast", "ultra-fast"] {
        let (data, _) = execute(
            &mut agent,
            RuntimeCommand::Fast,
            &[alias.into()],
            true,
            Value::Null,
        )
        .await
        .unwrap();
        assert_eq!(data["service_tier"], "ultrafast");
        assert_eq!(
            agent.provider_handle().service_tier().as_deref(),
            Some("ultrafast")
        );
    }
    agent.provider_handle().set_service_tier("off").unwrap();
    execute(&mut agent, RuntimeCommand::Fast, &[], true, Value::Null)
        .await
        .unwrap();
    assert_eq!(
        agent.provider_handle().service_tier().as_deref(),
        Some("priority")
    );
    execute(&mut agent, RuntimeCommand::Fast, &[], true, Value::Null)
        .await
        .unwrap();
    assert_eq!(agent.provider_handle().service_tier(), None);
    assert!(
        execute(&mut agent, RuntimeCommand::Subagent, &[], true, Value::Null)
            .await
            .is_err()
    );
    assert!(
        execute(
            &mut agent,
            RuntimeCommand::Transport,
            &["typo".into()],
            true,
            Value::Null
        )
        .await
        .is_err()
    );
}
#[test]
fn toggle_and_status_are_distinct() {
    assert_eq!(boolean_action(&[], true, true).unwrap(), Some(false));
    assert_eq!(
        boolean_action(&["status".into()], true, true).unwrap(),
        None
    );
    assert_eq!(boolean_action(&[], false, false).unwrap(), None);
    assert!(boolean_action(&["typo".into()], false, false).is_err());
    assert!(boolean_action(&["on".into(), "off".into()], false, false).is_err());
}
#[test]
fn role_arguments_preserve_model_and_task_and_reject_unsupported_resume() {
    let args = [
        "--model",
        "openai:gpt-5",
        "--type",
        "research",
        "inspect",
        "code",
    ]
    .map(str::to_string);
    assert_eq!(
        role_args(&args, "swarm").unwrap(),
        (
            Some("openai:gpt-5".into()),
            "research".into(),
            "inspect code".into()
        )
    );
    let args = ["openai:gpt-5", "inspect", "code"].map(str::to_string);
    assert_eq!(
        role_args(&args, "review").unwrap().0.as_deref(),
        Some("openai:gpt-5")
    );
    let rayu_args = ["rayu:claude-sonnet-4-5", "audit", "auth"].map(str::to_string);
    assert_eq!(
        role_args(&rayu_args, "review").unwrap(),
        (
            Some("rayu:claude-sonnet-4-5".into()),
            "review".into(),
            "audit auth".into()
        )
    );
    assert!(role_args(&["--model".into()], "swarm").is_err());
    assert!(role_args(&["--continue".into(), "session".into()], "swarm").is_err());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn rayu_credits_data_reports_auth_method_user_and_pacing_windows() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let keys = [
        "RAYU_AUTH_CONFIG_DIR",
        "RAYU_HOME",
        "RAYU_CONFIG_DIR",
        "RAYU_API_KEY",
        "RAYU_GATEWAY_URL",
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

    // 1. Signed-out state reports auth_method = "none" and user = null.
    let unconfigured = rayu_credits_data().await.unwrap();
    assert_eq!(unconfigured["configured"], false);
    assert_eq!(unconfigured["source"], "local");
    assert_eq!(unconfigured["auth_method"], "none");
    assert!(unconfigured["user"].is_null());

    // Spawn a minimal loopback gateway serving GET /v1/credits twice.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let body = serde_json::to_string(&json!({
            "plan": "plus",
            "planName": "Plus",
            "creditsPerPeriod": 5000.0,
            "usedCredits": 1250.5,
            "remainingCredits": 3749.5,
            "resetSeconds": 86400,
            "periodEnd": "2026-12-01T00:00:00Z",
            "topupBalance": 250.0,
            "topUpEnabled": true,
            "creditsPer5h": 500.0,
            "windowUsedCredits": 120.0,
            "windowRemainingCredits": 380.0,
            "windowResetSeconds": 7200,
            "sessionWindowMinutes": 300,
            "creditsPerWeek": 2000.0,
            "weekUsedCredits": 600.0,
            "weekRemainingCredits": 1400.0,
            "weekResetSeconds": 259200,
            "limitMode": "gated",
            "apiKey": {
                "keyId": 99,
                "creditLimit": 1000.0,
                "allowedModels": ["claude-sonnet-4"],
                "rateLimitRpm": 60
            }
        }))
        .unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        }
    });
    crate::env::set_var("RAYU_GATEWAY_URL", format!("http://{addr}"));

    // 2. OAuth session reports auth_method = "oauth", full user profile, and pacing windows.
    let session = crate::rayu::RayuSession {
        access_token: "jwt-access-token".into(),
        refresh_token: "jwt-refresh-token".into(),
        expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        user: crate::rayu::RayuSessionUser {
            id: 42,
            email: Some("alice@example.invalid".into()),
            display_name: Some("Alice".into()),
            avatar_url: Some("https://example.invalid/alice.png".into()),
            role: "member".into(),
        },
    };
    crate::rayu::write_session(&session).unwrap();
    let oauth_data = rayu_credits_data().await.unwrap();
    assert_eq!(oauth_data["configured"], true);
    assert_eq!(oauth_data["source"], "live");
    assert_eq!(oauth_data["auth_method"], "oauth");
    assert_eq!(oauth_data["user"]["id"], 42);
    assert_eq!(oauth_data["user"]["display_name"], "Alice");
    assert_eq!(oauth_data["user"]["email"], "alice@example.invalid");
    assert_eq!(
        oauth_data["user"]["avatar_url"],
        "https://example.invalid/alice.png"
    );
    assert_eq!(oauth_data["user"]["role"], "member");
    assert_eq!(oauth_data["credits"]["plan"], "plus");
    assert_eq!(oauth_data["credits"]["credits_per_5h"], 500.0);
    assert_eq!(oauth_data["credits"]["window_used_credits"], 120.0);
    assert_eq!(oauth_data["credits"]["window_remaining_credits"], 380.0);
    assert_eq!(oauth_data["credits"]["window_reset_seconds"], 7200);
    assert_eq!(oauth_data["credits"]["session_window_minutes"], 300);
    assert_eq!(oauth_data["credits"]["credits_per_week"], 2000.0);
    assert_eq!(oauth_data["credits"]["week_used_credits"], 600.0);
    assert_eq!(oauth_data["credits"]["week_remaining_credits"], 1400.0);
    assert_eq!(oauth_data["credits"]["week_reset_seconds"], 259200);

    // 3. API-key-only auth reports auth_method = "api_key" and user = null.
    crate::rayu::clear_session();
    crate::env::set_var("RAYU_API_KEY", "rayu_sk_live_credits_test_key");
    let apikey_data = rayu_credits_data().await.unwrap();
    assert_eq!(apikey_data["configured"], true);
    assert_eq!(apikey_data["auth_method"], "api_key");
    assert!(apikey_data["user"].is_null());
    assert_eq!(apikey_data["credits"]["api_key"]["key_id"], 99);
    assert_eq!(apikey_data["credits"]["credits_per_5h"], 500.0);
    assert_eq!(apikey_data["credits"]["credits_per_week"], 2000.0);

    server.await.unwrap();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn agents_profiles_and_subagent_model_roundtrip() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("RAYU_HOME");
    let old_cfg = std::env::var_os("RAYU_CONFIG_DIR");
    crate::env::set_var("RAYU_HOME", home.path());
    crate::env::set_var("RAYU_CONFIG_DIR", home.path());
    struct Restore(Option<std::ffi::OsString>, Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => crate::env::set_var("RAYU_HOME", v),
                None => crate::env::remove_var("RAYU_HOME"),
            }
            match &self.1 {
                Some(v) => crate::env::set_var("RAYU_CONFIG_DIR", v),
                None => crate::env::remove_var("RAYU_CONFIG_DIR"),
            }
            crate::config::invalidate_config_cache();
        }
    }
    let _restore = Restore(old_home, old_cfg);
    crate::config::invalidate_config_cache();

    let provider: Arc<dyn crate::provider::Provider> = Arc::new(NoInferenceProvider::default());
    let mut agent =
        crate::agent::Agent::new(provider.clone(), crate::tool::Registry::new(provider).await);

    // Add global persona profile + session persona profile
    let (added_global, _) = execute(
        &mut agent,
        RuntimeCommand::Agents,
        &[
            "global".into(),
            "profile".into(),
            "add".into(),
            "architect".into(),
            "rayu:claude-opus-4-5".into(),
            "--effort".into(),
            "high".into(),
            "System design and deep reviews".into(),
        ],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    let profiles = added_global["profiles"].as_array().unwrap();
    let arch = profiles.iter().find(|p| p["name"] == "architect").unwrap();
    assert_eq!(arch["scope"], "global");
    assert_eq!(arch["model"], "rayu:claude-opus-4-5");
    assert_eq!(arch["effort"], "high");

    let (added_session, _) = execute(
        &mut agent,
        RuntimeCommand::Agents,
        &[
            "profile".into(),
            "add".into(),
            "coder".into(),
            "rayu:claude-sonnet-4-5".into(),
            "--effort".into(),
            "medium".into(),
            "Fast edits and tests".into(),
        ],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    let profiles = added_session["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    let coder = profiles.iter().find(|p| p["name"] == "coder").unwrap();
    assert_eq!(coder["scope"], "session");

    // Assign role to persona profile and confirm effective resolution
    let (assigned, _) = execute(
        &mut agent,
        RuntimeCommand::Agents,
        &["review".into(), "architect".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(assigned["overrides"]["review"], "architect");
    assert_eq!(assigned["effective"]["review"], "rayu:claude-opus-4-5");

    // Subagent default model session + global roundtrip
    let (sub_data, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["coder".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_data["model"], "coder");

    let (sub_global, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["global".into(), "rayu:claude-sonnet-4-5".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_global["configured_default"], "rayu:claude-sonnet-4-5");

    // Remove session profile
    let (after_rm, _) = execute(
        &mut agent,
        RuntimeCommand::Agents,
        &["profile".into(), "rm".into(), "coder".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(after_rm["session_profiles"].as_array().unwrap().len(), 0);
    assert_eq!(after_rm["global_profiles"].as_array().unwrap().len(), 1);

    // Regression: `/subagent-model global show` must NOT write `"show"` to config.toml.
    let (sub_show, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["global".into(), "show".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_show["configured_default"], "rayu:claude-sonnet-4-5");
    assert!(sub_show.get("routes").is_some());

    // `/subagent-model inherit` saves explicit "inherit" (bypassing global pin);
    // `/subagent-model default` clears the session pin and restores the global default.
    let (sub_inherit, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["inherit".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_inherit["model"], "inherit");
    assert_eq!(sub_inherit["overrides"]["swarm"], "inherit");
    assert_eq!(sub_inherit["decision"]["inherited_parent"], true);
    assert_eq!(
        sub_inherit["decision"]["fallback_reason"],
        "explicit_inherit"
    );

    let (agents_after_inherit, _) =
        execute(&mut agent, RuntimeCommand::Agents, &[], true, Value::Null)
            .await
            .unwrap();
    assert_eq!(agents_after_inherit["overrides"]["swarm"], "inherit");
    assert_eq!(agents_after_inherit["subagent_model"], "inherit");

    let (sub_cleared, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["default".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert!(sub_cleared["model"].is_null());
    assert!(sub_cleared["overrides"].get("swarm").is_none());
    assert_eq!(sub_cleared["decision"]["source"], "global_config");
    assert_eq!(sub_cleared["decision"]["model"], "claude-sonnet-4-5");

    // Writing via `/agents swarm` is immediately visible to `/subagent-model` (and lock-free).
    let (agents_set, _) = execute(
        &mut agent,
        RuntimeCommand::Agents,
        &["swarm".into(), "rayu:worker-from-agents".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(agents_set["overrides"]["swarm"], "rayu:worker-from-agents");
    assert_eq!(agents_set["subagent_model"], "rayu:worker-from-agents");

    let (sub_from_agents, _) = execute(
        &mut agent,
        RuntimeCommand::SubagentModel,
        &["show".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(sub_from_agents["model"], "rayu:worker-from-agents");
    assert_eq!(sub_from_agents["decision"]["model"], "worker-from-agents");
    assert_eq!(sub_from_agents["decision"]["route_api_method"], "rayu");

    let (lock_free_agents, _) = execute_agents_lock_free(
        agent.session_id(),
        &agent.provider_handle(),
        rayucode_core::product::Product::Cli,
        &[],
    )
    .unwrap();
    assert_eq!(
        lock_free_agents["subagent_model"],
        "rayu:worker-from-agents"
    );
    assert_eq!(
        lock_free_agents["overrides"]["swarm"],
        "rayu:worker-from-agents"
    );

    // Regression: global agents snapshot resolves profile references in `effective` and includes `routes`.
    let _ = crate::config::Config::set_agent_model_default("review", Some("architect"));
    let global_snap = global_agents_snapshot_json(
        &agent.provider_handle(),
        rayucode_core::product::Product::Cli,
    );
    assert_eq!(global_snap["effective"]["review"], "rayu:claude-opus-4-5");
    assert!(global_snap.get("routes").is_some());

    // Regression: skills disable/enable persists `[skills] disabled` and filters SkillRegistry::load_global.
    let skill_dir = home.path().join("skills").join("demo-parity-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-parity-skill\ndescription: Parity test skill\n---\nInstructions body.",
    )
    .unwrap();
    let (skills_disabled, _) = execute(
        &mut agent,
        RuntimeCommand::Skills,
        &["disable".into(), "demo-parity-skill".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    let disabled_entry = skills_disabled["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "demo-parity-skill")
        .expect("skill listed even when disabled");
    assert_eq!(disabled_entry["enabled"], false);
    assert!(
        !crate::skill::SkillRegistry::load_global()
            .unwrap()
            .contains("demo-parity-skill"),
        "disabled skill must be excluded from active SkillRegistry"
    );
    let (skills_enabled, _) = execute(
        &mut agent,
        RuntimeCommand::Skills,
        &["enable".into(), "demo-parity-skill".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    let enabled_entry = skills_enabled["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "demo-parity-skill")
        .unwrap();
    assert_eq!(enabled_entry["enabled"], true);
    assert!(
        crate::skill::SkillRegistry::load_global()
            .unwrap()
            .contains("demo-parity-skill")
    );

    // Regression: memory list returns instruction_files (including CLAUDE.md) and graph_entries, and context returns granular breakdown.
    std::fs::write(home.path().join("AGENTS.md"), "# Test repo instructions\n").unwrap();
    std::fs::write(
        home.path().join("CLAUDE.md"),
        "# Test Claude instructions\n",
    )
    .unwrap();
    let (mem_list, _) = execute(
        &mut agent,
        RuntimeCommand::Memory,
        &[
            "list".into(),
            "--working-dir".into(),
            home.path().display().to_string(),
        ],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    assert!(
        mem_list["instruction_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "AGENTS.md")
    );
    assert!(
        mem_list["instruction_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "CLAUDE.md")
    );
    assert!(mem_list["graph_entries"].is_array());

    let (ctx_data, _) = execute(
        &mut agent,
        RuntimeCommand::Context,
        &["status".into()],
        true,
        Value::Null,
    )
    .await
    .unwrap();
    let tb = &ctx_data["token_breakdown"];
    assert!(tb.get("system_base").is_some());
    assert!(tb.get("instruction_files").is_some());
    assert!(tb.get("skills").is_some());
    assert!(tb.get("builtin_tools").is_some());
    assert!(tb.get("mcp_tools").is_some());
}

#[tokio::test]
async fn subagent_effort_command_scopes_persist_without_mutating_models() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("RAYU_HOME");
    let old_effort_env = std::env::var_os("RAYU_SWARM_EFFORT");
    crate::env::set_var("RAYU_HOME", home.path());
    crate::env::remove_var("RAYU_SWARM_EFFORT");
    crate::config::Config::invalidate_cache();

    let result: anyhow::Result<()> = async {
        let provider: Arc<dyn crate::provider::Provider> = Arc::new(NoInferenceProvider::default());
        let registry = crate::tool::Registry::new(provider.clone()).await;
        let mut agent = Agent::new_with_initial_working_dir(provider.clone(), registry, home.path().to_str());
        let sid = agent.session_id().to_string();
        let product = rayucode_core::product::Product::Desktop;

        // Pin a session model first; effort writes must never alter it.
        let (initial, _) = execute_for_product(
            &mut agent,
            RuntimeCommand::SubagentModel,
            &["openai-api:gpt-5.5".into()],
            false,
            Value::Null,
            product,
        )
        .await
        .unwrap();
        assert_eq!(initial["supports_effort_override"], Value::Bool(true));
        assert!(initial["session_effort"].is_null());
        assert!(initial["configured_effort"].is_null());
        let pinned_model = initial["model"].clone();
        let pinned_default = initial["configured_default"].clone();

        let (set_sess, _) = execute_for_product(
            &mut agent,
            RuntimeCommand::SubagentModel,
            &["effort".into(), " High ".into()],
            false,
            Value::Null,
            product,
        )
        .await
        .unwrap();
        assert_eq!(set_sess["session_effort"], "high");
        assert_eq!(set_sess["model"], pinned_model);
        assert_eq!(crate::session::Session::read_subagent_effort(&sid).as_deref(), Some("high"));

        // Global effort stays separate from session effort and model default.
        let (set_glob, _) = execute_for_product(
            &mut agent,
            RuntimeCommand::SubagentModel,
            &["global".into(), "effort".into(), "medium".into()],
            false,
            Value::Null,
            product,
        )
        .await
        .unwrap();
        assert_eq!(set_glob["configured_effort"], "medium");
        assert_eq!(set_glob["model"], pinned_model);
        assert_eq!(set_glob["configured_default"], pinned_default);
        assert_eq!(crate::config::Config::load().agents.swarm_model, pinned_default.as_str().map(str::to_string));

        // Session status still reports its own override alongside global.
        let (status, _) = execute_subagent_model_lock_free(
            &sid,
            &provider,
            product,
            &["status".into()],
        )
        .unwrap();
        assert_eq!(status["session_effort"], "high");
        assert_eq!(status["configured_effort"], "medium");
        assert_eq!(status["supports_effort_override"], Value::Bool(true));

        // "none" is a real effort value, not a clear sentinel.
        let (set_none, _) = execute_subagent_model_lock_free(
            &sid,
            &provider,
            product,
            &["global".into(), "effort".into(), "none".into()],
        )
        .unwrap();
        assert_eq!(set_none["configured_effort"], "none");

        // Lock-free session write is visible to live status and isolated per session.
        let (lf_set, _) = execute_subagent_model_lock_free(
            &sid,
            &provider,
            product,
            &["effort".into(), "xhigh".into()],
        )
        .unwrap();
        assert_eq!(lf_set["session_effort"], "xhigh");
        assert_eq!(lf_set["model"], pinned_model);
        let (live_status, _) = execute_for_product(
            &mut agent,
            RuntimeCommand::SubagentModel,
            &["status".into()],
            false,
            Value::Null,
            product,
        )
        .await
        .unwrap();
        assert_eq!(live_status["session_effort"], "xhigh");
        assert_eq!(crate::session::Session::read_subagent_effort("other-session"), None);

        // Invalid effort values / arity reject without changing effort or model.
        assert!(execute_subagent_model_lock_free(
            &sid, &provider, product, &["effort".into(), "not-a-level".into()],
        )
        .is_err());
        assert!(execute_subagent_model_lock_free(
            &sid, &provider, product, &["effort".into()],
        )
        .is_err());
        assert!(execute_for_product(
            &mut agent,
            RuntimeCommand::SubagentModel,
            &["global".into(), "effort".into(), "nope".into()],
            false,
            Value::Null,
            product,
        )
        .await
        .is_err());
        assert_eq!(crate::session::Session::read_subagent_effort(&sid).as_deref(), Some("xhigh"));
        assert_eq!(crate::config::Config::load().agents.swarm_effort.as_deref(), Some("none"));

        // "default" clears ONLY the targeted scope's effort, preserving model and other scope.
        let (cleared_sess, _) = execute_subagent_model_lock_free(
            &sid, &provider, product, &["effort".into(), "default".into()],
        )
        .unwrap();
        assert!(cleared_sess["session_effort"].is_null());
        assert_eq!(cleared_sess["configured_effort"], "none");
        assert_eq!(cleared_sess["model"], pinned_model);

        let (cleared_glob, _) = execute_for_product(
            &mut agent,
            RuntimeCommand::SubagentModel,
            &["global".into(), "effort".into(), "default".into()],
            false,
            Value::Null,
            product,
        )
        .await
        .unwrap();
        assert!(cleared_glob["configured_effort"].is_null());
        assert_eq!(cleared_glob["configured_default"], pinned_default);
        assert!(crate::config::Config::load().agents.swarm_effort.is_none());

        assert!(!command_mutates_agent_models(RuntimeCommand::SubagentModel, &["effort".into(), "low".into()]));
        assert!(!command_mutates_agent_models(RuntimeCommand::SubagentModel, &["global".into(), "effort".into(), "low".into()]));
        Ok(())
    }
    .await;

    crate::config::Config::invalidate_cache();
    if let Some(value) = old_home {
        crate::env::set_var("RAYU_HOME", value);
    } else {
        crate::env::remove_var("RAYU_HOME");
    }
    if let Some(value) = old_effort_env {
        crate::env::set_var("RAYU_SWARM_EFFORT", value);
    }
    crate::config::Config::invalidate_cache();
    result.unwrap();
}

#[path = "runtime_commands_tests/part_02.rs"]
mod part_02;
