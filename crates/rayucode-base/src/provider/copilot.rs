//! Disconnected Copilot compatibility shim.
//!
//! Both `rayucode-provider-copilot` and `rayucode-provider-copilot-runtime` have
//! been moved to `crates/un-use-provider/` and disconnected from the Rayu-only
//! build.

pub use rayucode_provider_core::PremiumMode;

pub const DEFAULT_MODEL: &str = "claude-sonnet-4.6";

pub const FALLBACK_MODELS: &[&str] = &[
    "claude-sonnet-4.6",
    "claude-sonnet-4.5",
    "claude-haiku-4.5",
    "claude-opus-4.6",
    "claude-opus-4.6-fast",
    "claude-opus-4.5",
    "claude-sonnet-4",
    "gemini-3-pro-preview",
    "gpt-5.4",
    "gpt-5.4-pro",
    "gpt-5.3-codex",
    "gpt-5.2-codex",
    "gpt-5.2",
    "gpt-5.1-codex-max",
    "gpt-5.1-codex",
    "gpt-5.1",
    "gpt-5.1-codex-mini",
    "gpt-5-mini",
    "gpt-4.1",
];

pub fn is_known_display_model(model: &str) -> bool {
    FALLBACK_MODELS.contains(&model)
}

/// Whether GitHub Copilot credentials are present (GitHub OAuth token).
pub fn has_credentials() -> bool {
    crate::auth::copilot::has_copilot_credentials()
}
