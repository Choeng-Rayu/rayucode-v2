use anyhow::Result;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use rayucode::auth::{AuthState, AuthStatus};
use rayucode::provider::external;
use rayucode::provider_catalog::{
    OPENAI_COMPAT_LOGIN_PROVIDER, RAYU_LOGIN_PROVIDER, login_providers, openai_compatible_profiles,
};
use rayucode::tui::login_picker::{LoginPicker, LoginPickerItem, LoginPickerSummary};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, OnceLock};

static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn tracked_env_vars() -> Vec<String> {
    let mut keys: HashSet<String> = [
        "HOME",
        "APPDATA",
        "XDG_CONFIG_HOME",
        "RAYU_HOME",
        "NO_PROXY",
        "no_proxy",
        "RAYU_API_KEY",
        "RAYU_API_URL",
        "RAYU_WEB_URL",
        "RAYU_GATEWAY_URL",
        "RAYU_AUTH_CONFIG_DIR",
        "RAYU_CONFIG_DIR",
        "USE_RAYU_OAUTH",
    ]
    .into_iter()
    .map(ToString::to_string)
    .collect();

    for profile in openai_compatible_profiles() {
        keys.insert(profile.api_key_env.to_string());
    }

    let mut keys: Vec<_> = keys.into_iter().collect();
    keys.sort();
    keys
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
            .prefix("rayu-auth-flow-")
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
fn every_login_provider_has_auth_status_and_tui_copy_metadata() -> Result<()> {
    let _env = TestEnv::new()?;
    let status = AuthStatus::default();

    for provider in login_providers() {
        assert!(!provider.id.trim().is_empty(), "provider id must be set");
        assert!(
            !provider.display_name.trim().is_empty(),
            "{} display name must be set",
            provider.id
        );
        assert!(
            !provider.menu_detail.trim().is_empty(),
            "{} setup copy must be set",
            provider.id
        );
        assert!(
            !provider.auth_kind.label().trim().is_empty(),
            "{} auth kind label must be set",
            provider.id
        );
        assert!(
            !status
                .method_detail_for_provider(*provider)
                .trim()
                .is_empty(),
            "{} detected setup copy must be renderable",
            provider.id
        );
    }

    Ok(())
}

#[test]
fn startup_registers_only_rayu_external_runtime() {
    rayucode::cli::startup::register_external_provider_runtimes();
    assert!(
        external::external_provider_registered(external::RAYU_RUNTIME),
        "Rayu runtime must be registered at startup"
    );
    for removed in [
        external::ANTHROPIC_RUNTIME,
        external::OPENAI_RUNTIME,
        external::COPILOT_RUNTIME,
        external::ANTIGRAVITY_RUNTIME,
        external::GEMINI_RUNTIME,
        external::CURSOR_RUNTIME,
        external::GROK_BUILD_RUNTIME,
    ] {
        assert!(
            !external::external_provider_registered(removed),
            "disconnected third-party runtime `{removed}` must not be registered"
        );
    }
}

fn buffer_to_text(buffer: &Buffer) -> String {
    let area = buffer.area;
    let mut out = String::new();
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn login_picker_renders_rayu_and_compat_copy() -> Result<()> {
    let mut picker = LoginPicker::with_summary(
        " Login ",
        vec![
            LoginPickerItem::new(
                1,
                RAYU_LOGIN_PROVIDER,
                AuthState::NotConfigured,
                "Sign in with Rayu account or RAYU_API_KEY",
            ),
            LoginPickerItem::new(
                2,
                OPENAI_COMPAT_LOGIN_PROVIDER,
                AuthState::Available,
                "http://localhost:11434/v1 configured; no API key required",
            ),
        ],
        LoginPickerSummary {
            ready_count: 1,
            recommended_count: 1,
            ..LoginPickerSummary::default()
        },
    );

    let backend = TestBackend::new(120, 44);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| picker.render(frame))?;
    let text = buffer_to_text(terminal.backend().buffer());

    assert!(
        text.contains("Rayu"),
        "login picker should render Rayu entry:\n{text}"
    );
    assert!(
        text.contains("Press Enter to begin login."),
        "login picker should render enter hint:\n{text}"
    );

    Ok(())
}
