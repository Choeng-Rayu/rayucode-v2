//! Provider-matrix integration contract for the Rayu-only engine build.
//!
//! All third-party provider crates live disconnected in `crates/un-use-provider/`.
//! These tests verify that:
//! - only the Rayu runtime (`rayu`: OAuth account + `RAYU_API_KEY`) is registered
//!   and selectable;
//! - explicit third-party provider choices fail cleanly without panicking;
//! - `ProviderChoice::Auto` and `ProviderChoice::Rayu` initialize the Rayu
//!   runtime cleanly when a Rayu credential is configured; and
//! - disconnected third-party helpers (such as AWS Bedrock) never claim live
//!   credentials.

use anyhow::Result;
use rayucode::auth::AuthStatus;
use rayucode::cli::provider_init::{ProviderChoice, init_provider_for_validation};
use rayucode::provider::external;
use rayucode::provider_catalog::{login_providers, server_bootstrap_login_providers};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, OnceLock};

static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_env() -> MutexGuard<'static, ()> {
    let mutex = ENV_LOCK.get_or_init(|| Mutex::new(()));
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn tracked_env_vars() -> Vec<String> {
    let keys: HashSet<&str> = [
        "HOME",
        "APPDATA",
        "XDG_CONFIG_HOME",
        "RAYU_HOME",
        "RAYU_AUTH_CONFIG_DIR",
        "RAYU_CONFIG_DIR",
        "RAYU_API_KEY",
        "RAYU_API_URL",
        "RAYU_WEB_URL",
        "RAYU_GATEWAY_URL",
        "RAYU_ACTIVE_PROVIDER",
        "RAYU_RUNTIME_PROVIDER",
        "RAYU_INITIAL_PROVIDER_EXPLICIT",
        "RAYU_PROVIDER_PROFILE_ACTIVE",
        "RAYU_PROVIDER_PROFILE_NAME",
        "RAYU_NAMED_PROVIDER_PROFILE",
        "USE_RAYU_OAUTH",
        "AWS_BEARER_TOKEN_BEDROCK",
        "RAYU_BEDROCK_REGION",
        "OPENROUTER_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
    ]
    .into_iter()
    .collect();
    let mut sorted: Vec<String> = keys.into_iter().map(ToString::to_string).collect();
    sorted.sort();
    sorted
}

struct TestEnv {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(String, Option<String>)>,
    _temp: tempfile::TempDir,
}

impl TestEnv {
    fn new() -> Result<Self> {
        let lock = lock_env();
        let temp = tempfile::Builder::new()
            .prefix("rayu-provider-matrix-")
            .tempdir()?;
        let saved = tracked_env_vars()
            .into_iter()
            .map(|key| {
                let value = std::env::var(&key).ok();
                (key, value)
            })
            .collect::<Vec<_>>();

        for (key, _) in &saved {
            rayucode::env::remove_var(key);
        }

        rayucode::env::set_var("HOME", temp.path());
        rayucode::env::set_var("XDG_CONFIG_HOME", temp.path().join("config"));
        rayucode::env::set_var("APPDATA", temp.path().join("AppData").join("Roaming"));
        rayucode::env::set_var("RAYU_HOME", temp.path().join("rayu-home"));
        rayucode::env::set_var("RAYU_AUTH_CONFIG_DIR", temp.path().join("rayu-config"));
        rayucode::env::set_var("RAYU_CONFIG_DIR", temp.path().join("rayu-config"));
        AuthStatus::invalidate_cache();

        Ok(Self {
            _lock: lock,
            saved,
            _temp: temp,
        })
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            if let Some(value) = value {
                rayucode::env::set_var(key, value);
            } else {
                rayucode::env::remove_var(key);
            }
        }
        AuthStatus::invalidate_cache();
    }
}

#[test]
fn provider_matrix_registers_only_rayu_runtime_and_disconnects_bedrock() -> Result<()> {
    let _env = TestEnv::new()?;
    rayucode::cli::startup::register_external_provider_runtimes();

    assert!(external::external_provider_registered(
        external::RAYU_RUNTIME
    ));
    for disconnected in [
        external::ANTHROPIC_RUNTIME,
        external::OPENAI_RUNTIME,
        external::COPILOT_RUNTIME,
        external::ANTIGRAVITY_RUNTIME,
        external::GEMINI_RUNTIME,
        external::CURSOR_RUNTIME,
        external::GROK_BUILD_RUNTIME,
    ] {
        assert!(
            !external::external_provider_registered(disconnected),
            "disconnected provider `{disconnected}` must not be registered"
        );
    }

    assert!(
        external::instantiate_openrouter_runtime(external::OpenRouterRuntimeSpec::Default).is_err(),
        "OpenRouter runtime factory must remain unregistered"
    );

    rayucode::env::set_var(
        rayucode::provider::bedrock::API_KEY_ENV,
        "test-bedrock-token",
    );
    rayucode::env::set_var(rayucode::provider::bedrock::REGION_ENV, "us-east-1");
    assert!(
        !rayucode::provider::bedrock::BedrockProvider::has_credentials(),
        "disconnected Bedrock shim must never report active credentials"
    );

    Ok(())
}

#[tokio::test]
async fn provider_matrix_rayu_api_key_initializes_rayu_runtime_for_explicit_and_auto() -> Result<()>
{
    let _env = TestEnv::new()?;
    rayucode::env::set_var("RAYU_API_KEY", "rayu_sk_live_matrix_test_key");
    AuthStatus::invalidate_cache();

    let explicit = init_provider_for_validation(&ProviderChoice::Rayu, None).await?;
    assert_eq!(explicit.name(), "rayu");

    let auto = init_provider_for_validation(&ProviderChoice::Auto, None).await?;
    assert_eq!(
        auto.display_name(),
        rayucode::rayu::RAYU_PROVIDER_DISPLAY_NAME
    );

    Ok(())
}

#[tokio::test]
async fn provider_matrix_disconnected_third_party_choices_fail_cleanly() -> Result<()> {
    let _env = TestEnv::new()?;
    rayucode::env::set_var("RAYU_API_KEY", "rayu_sk_live_matrix_test_key");
    AuthStatus::invalidate_cache();

    for choice in [
        ProviderChoice::Cursor,
        ProviderChoice::Gemini,
        ProviderChoice::Antigravity,
        ProviderChoice::GrokBuild,
        ProviderChoice::Deepseek,
        ProviderChoice::OpenaiCompatible,
    ] {
        let err = init_provider_for_validation(&choice, None)
            .await
            .err()
            .unwrap_or_else(|| panic!("disconnected choice {choice:?} must fail"));
        assert!(
            !err.to_string().is_empty(),
            "error for disconnected choice {choice:?} must be descriptive"
        );
    }

    Ok(())
}

#[test]
fn provider_matrix_login_catalog_contains_rayu() -> Result<()> {
    let _env = TestEnv::new()?;
    assert!(
        login_providers().iter().any(|p| p.id == "rayu"),
        "login_providers() must expose rayu"
    );
    assert!(
        server_bootstrap_login_providers()
            .iter()
            .any(|p| p.id == "rayu"),
        "server_bootstrap_login_providers() must expose rayu"
    );
    Ok(())
}
