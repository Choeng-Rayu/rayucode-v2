//! Single source of truth for inspecting active Rayu credentials across CLI,
//! pre-UI setup, in-TUI auth panels, header chrome, and diagnostics.

use rayucode_core::product::Product;

use super::apikey::{
    ApiKeyVerdict, cached_verdict_and_plan_for_key, env_file_display, mask_api_key_preview,
    read_api_key_from_env_file, read_api_key_from_providers_json, read_env_api_key,
};
use super::session::{has_usable_session_for, read_session_for};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeySource {
    EnvVar,
    SavedEnvFile,
    LegacyProvidersJson,
}

impl ApiKeySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::EnvVar => "$RAYU_API_KEY",
            Self::SavedEnvFile => "rayu.env",
            Self::LegacyProvidersJson => "providers.json",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveRayuCredential {
    OAuth {
        email: Option<String>,
        display_name: Option<String>,
        expires_at: i64,
    },
    ApiKey {
        source: ApiKeySource,
        masked_preview: String,
        verdict: Option<ApiKeyVerdict>,
        plan_name: Option<String>,
    },
    SignedOut,
}

/// Complete, non-secret snapshot of Rayu authentication state for a product.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RayuAuthSnapshot {
    pub active: ActiveRayuCredential,
    pub has_oauth_session: bool,
    pub oauth_email: Option<String>,
    pub oauth_display_name: Option<String>,
    pub saved_api_key_masked: Option<String>,
    pub env_api_key_masked: Option<String>,
    pub legacy_api_key_masked: Option<String>,
    pub oauth_shadows_api_key: bool,
    pub env_overrides_saved_key: bool,
    pub api_key_verdict: Option<ApiKeyVerdict>,
    pub api_key_plan_name: Option<String>,
    pub env_file_display: String,
}

impl RayuAuthSnapshot {
    pub fn load() -> Self {
        Self::load_for(Product::current())
    }

    pub fn load_for(product: Product) -> Self {
        let has_oauth_session = has_usable_session_for(product);
        let session = has_oauth_session
            .then(|| read_session_for(product))
            .flatten();
        let oauth_email = session.as_ref().and_then(|s| s.user.email.clone());
        let oauth_display_name = session.as_ref().and_then(|s| s.user.display_name.clone());

        let env_key = read_env_api_key();
        let saved_key = read_api_key_from_env_file();
        let legacy_key = read_api_key_from_providers_json();

        let env_overrides_saved_key = matches!(
            (env_key.as_deref(), saved_key.as_deref()),
            (Some(env_val), Some(saved_val)) if env_val != saved_val
        );

        let (active_key, active_source) = if let Some(ref key) = env_key {
            (Some(key.as_str()), Some(ApiKeySource::EnvVar))
        } else if let Some(ref key) = saved_key {
            (Some(key.as_str()), Some(ApiKeySource::SavedEnvFile))
        } else if let Some(ref key) = legacy_key {
            (Some(key.as_str()), Some(ApiKeySource::LegacyProvidersJson))
        } else {
            (None, None)
        };

        let (api_key_verdict, api_key_plan_name) = active_key
            .map(cached_verdict_and_plan_for_key)
            .unwrap_or((None, None));

        let env_api_key_masked = env_key.as_deref().map(mask_api_key_preview);
        let saved_api_key_masked = saved_key.as_deref().map(mask_api_key_preview);
        let legacy_api_key_masked = legacy_key.as_deref().map(mask_api_key_preview);

        let active = if let Some(sess) = session {
            ActiveRayuCredential::OAuth {
                email: sess.user.email,
                display_name: sess.user.display_name,
                expires_at: sess.expires_at,
            }
        } else if let (Some(key), Some(source)) = (active_key, active_source) {
            ActiveRayuCredential::ApiKey {
                source,
                masked_preview: mask_api_key_preview(key),
                verdict: api_key_verdict,
                plan_name: api_key_plan_name.clone(),
            }
        } else {
            ActiveRayuCredential::SignedOut
        };

        let oauth_shadows_api_key = has_oauth_session
            && (env_api_key_masked.is_some()
                || saved_api_key_masked.is_some()
                || legacy_api_key_masked.is_some());

        Self {
            active,
            has_oauth_session,
            oauth_email,
            oauth_display_name,
            saved_api_key_masked,
            env_api_key_masked,
            legacy_api_key_masked,
            oauth_shadows_api_key,
            env_overrides_saved_key,
            api_key_verdict,
            api_key_plan_name,
            env_file_display: env_file_display(),
        }
    }

    pub fn is_signed_in(&self) -> bool {
        !matches!(self.active, ActiveRayuCredential::SignedOut)
    }

    pub fn has_saved_api_key(&self) -> bool {
        self.saved_api_key_masked.is_some()
    }

    pub fn has_env_api_key(&self) -> bool {
        self.env_api_key_masked.is_some()
    }

    pub fn oauth_label(&self) -> Option<&str> {
        self.oauth_email
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.oauth_display_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
    }

    /// Compact single-line description for header chrome and banners.
    pub fn short_status_label(&self) -> String {
        match &self.active {
            ActiveRayuCredential::OAuth {
                email,
                display_name,
                ..
            } => {
                let who = email
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| display_name.as_deref().filter(|s| !s.trim().is_empty()))
                    .unwrap_or("browser account");
                format!("rayu · {who}")
            }
            ActiveRayuCredential::ApiKey {
                source,
                masked_preview,
                verdict,
                ..
            } => {
                let tail = short_key_tail(masked_preview);
                let suffix = match verdict {
                    Some(ApiKeyVerdict::Invalid) => " · invalid",
                    Some(ApiKeyVerdict::NoCredit) => " · no credits",
                    _ => "",
                };
                match source {
                    ApiKeySource::EnvVar => format!("rayu · $RAYU_API_KEY {tail}{suffix}"),
                    ApiKeySource::SavedEnvFile => format!("rayu · API key {tail}{suffix}"),
                    ApiKeySource::LegacyProvidersJson => {
                        format!("rayu · legacy key {tail}{suffix}")
                    }
                }
            }
            ActiveRayuCredential::SignedOut => "rayu · signed out".to_string(),
        }
    }
}

fn short_key_tail(masked_preview: &str) -> &str {
    masked_preview
        .strip_prefix(super::apikey::RAYU_API_KEY_PREFIX)
        .unwrap_or(masked_preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rayu::{
        RAYU_API_KEY_ENV, RayuSession, RayuSessionUser, activate_api_key, logout_session_only,
        mask_secret_input, normalize_api_key_input, record_daemon_startup_saved_api_key,
        save_api_key, sync_daemon_env_key_from_saved_file, write_session,
    };

    fn sample_session(uid: i64, email: &str) -> RayuSession {
        RayuSession {
            access_token: "access-token-value".into(),
            refresh_token: "refresh-token-value".into(),
            expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
            user: RayuSessionUser {
                id: uid,
                email: Some(email.into()),
                display_name: Some("Tester".into()),
                avatar_url: None,
                role: "user".into(),
            },
        }
    }

    #[test]
    fn normalize_and_mask_api_key_inputs() {
        assert_eq!(
            normalize_api_key_input("  \"rayu_sk_live_abc123456789\" \r\n"),
            "rayu_sk_live_abc123456789"
        );
        assert_eq!(
            normalize_api_key_input("export RAYU_API_KEY='rayu_sk_live_xyz987654321'\n"),
            "rayu_sk_live_xyz987654321"
        );
        assert_eq!(
            normalize_api_key_input("RAYU_API_KEY=rayu_sk_live_plain12345"),
            "rayu_sk_live_plain12345"
        );
        assert_eq!(normalize_api_key_input("sk-not-rayu"), "sk-not-rayu");
        assert_eq!(
            mask_api_key_preview("rayu_sk_live_SUPER_SECRET_1234"),
            "rayu_sk_live_••••1234"
        );
        assert_eq!(mask_secret_input("abc\ndef"), "***\n***");
    }

    #[test]
    fn snapshot_tracks_oauth_api_key_shadowing_and_env_override() {
        let _env = super::super::test_support::RayuTestEnv::new();

        let empty = RayuAuthSnapshot::load();
        assert!(!empty.is_signed_in());
        assert_eq!(empty.short_status_label(), "rayu · signed out");

        save_api_key("rayu_sk_live_saved_key_1111").unwrap();
        let saved = RayuAuthSnapshot::load();
        assert!(saved.is_signed_in());
        assert!(matches!(
            saved.active,
            ActiveRayuCredential::ApiKey {
                source: ApiKeySource::SavedEnvFile,
                ..
            }
        ));
        assert_eq!(saved.short_status_label(), "rayu · API key ••••1111");

        crate::env::set_var(RAYU_API_KEY_ENV, "rayu_sk_live_shell_key_2222");
        let overridden = RayuAuthSnapshot::load();
        assert!(overridden.env_overrides_saved_key);
        assert!(matches!(
            overridden.active,
            ActiveRayuCredential::ApiKey {
                source: ApiKeySource::EnvVar,
                ..
            }
        ));

        write_session(&sample_session(42, "dev@rayu.dev")).unwrap();
        let oauth_win = RayuAuthSnapshot::load();
        assert!(oauth_win.has_oauth_session);
        assert!(oauth_win.oauth_shadows_api_key);
        assert_eq!(oauth_win.short_status_label(), "rayu · dev@rayu.dev");

        logout_session_only().unwrap();
        let after_session_logout = RayuAuthSnapshot::load();
        assert!(!after_session_logout.has_oauth_session);
        assert!(after_session_logout.has_saved_api_key());
    }

    #[test]
    fn activate_api_key_purges_prior_oauth_user_scoped_caches() {
        let env = super::super::test_support::RayuTestEnv::new();
        write_session(&sample_session(77, "cached@rayu.dev")).unwrap();

        let entitlements = env.path().join("rayu-entitlements-77.json");
        let usage = env.path().join("rayu-feature-usage-77.json");
        std::fs::write(&entitlements, "{}").unwrap();
        std::fs::write(&usage, "{}").unwrap();

        activate_api_key("  export RAYU_API_KEY=\"rayu_sk_live_fresh_key_9999\" ").unwrap();

        assert!(
            !entitlements.exists(),
            "user-scoped entitlements cache must be purged before session deletion"
        );
        assert!(
            !usage.exists(),
            "user-scoped feature-usage cache must be purged before session deletion"
        );
    }

    #[test]
    fn daemon_env_key_adopts_saved_file_only_after_change() {
        let _env = super::super::test_support::RayuTestEnv::new();
        crate::env::set_var(RAYU_API_KEY_ENV, "rayu_sk_live_initial_env_0001");
        record_daemon_startup_saved_api_key();

        // No change to rayu.env yet: startup env var keeps precedence.
        assert!(!sync_daemon_env_key_from_saved_file());
        assert_eq!(
            crate::rayu::configured_api_key().as_deref(),
            Some("rayu_sk_live_initial_env_0001")
        );

        // User explicitly saves a new key into rayu.env from client process.
        save_api_key("rayu_sk_live_updated_saved_0002").unwrap();
        assert!(sync_daemon_env_key_from_saved_file());
        assert_eq!(
            crate::rayu::configured_api_key().as_deref(),
            Some("rayu_sk_live_updated_saved_0002")
        );

        // Clearing rayu.env (e.g. via /logout or RayuCode Auth sign-in) clears
        // the previously adopted in-process daemon env copy too.
        crate::rayu::clear_saved_api_key().unwrap();
        assert!(sync_daemon_env_key_from_saved_file());
        assert_eq!(crate::rayu::configured_api_key(), None);
        assert!(std::env::var_os(RAYU_API_KEY_ENV).is_none());

        // Saving a key when no env var is set still signals a rayu.env change
        // so daemon caches and validation verdicts reset.
        save_api_key("rayu_sk_live_file_only_0003").unwrap();
        assert!(sync_daemon_env_key_from_saved_file());
        assert!(!sync_daemon_env_key_from_saved_file());
        assert_eq!(
            crate::rayu::configured_api_key().as_deref(),
            Some("rayu_sk_live_file_only_0003")
        );
    }
}
