//! Shared Rayu authentication state machine, async runner, and theme-aware
//! ratatui renderer reused by both the standalone pre-UI setup wizard and the
//! in-TUI docked `/login`, `/logout`, and `/account` panel.

pub mod render;
pub mod runner;
pub mod state;

#[cfg(test)]
mod tests;

pub use runner::{RayuAuthOutcome, RayuAuthRunner};
pub use state::{
    AccountHubAction, AuthPromptReason, LogoutOption, LogoutScope, RayuAuthConfig, RayuAuthEffect,
    RayuAuthInitialView, RayuAuthState, RayuAuthView,
};
